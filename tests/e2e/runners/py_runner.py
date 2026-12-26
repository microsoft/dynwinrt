# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""
E2E test runner for Python generated bindings.

Reads e2e_specs.json, imports generated Python modules,
and executes checks against real WinRT APIs.

Usage:
    python tests/e2e/runners/py_runner.py --specs tests/e2e/e2e_specs.json --generated tests/e2e/e2e_generated/python_bindings --output results.json
"""

import argparse
import asyncio
import importlib
import inspect
import json
import re
import runpy
import subprocess
import sys
import os
import textwrap
import threading

from runtime_diagnostics import watch_diagnostics


_WINRT_UINT_SUFFIXES = {'int8', 'int16', 'int32', 'int64'}
_RELEASED_REASON = (
    'has been released (its projected_lifetime_scope() or managed COM '
    'apartment exited, or '
    'release_projected() / DynWinRTValue.release() was called) and '
    'can no longer be used.'
)


def collapse_winrt_uint_tokens(name: str) -> str:
    tokens = name.split('_')
    collapsed = []
    index = 0
    while index < len(tokens):
        if (
            tokens[index] == 'u'
            and index + 1 < len(tokens)
            and tokens[index + 1] in _WINRT_UINT_SUFFIXES
        ):
            collapsed.append(f'u{tokens[index + 1]}')
            index += 2
        else:
            collapsed.append(tokens[index])
            index += 1
    return '_'.join(collapsed)


def to_snake_case(name: str) -> str:
    """Convert PascalCase/camelCase to snake_case."""
    value = re.sub(r'(.)([A-Z][a-z]+)', r'\1_\2', name)
    value = re.sub(r'([a-z0-9])([A-Z])', r'\1_\2', value).lstrip('_').lower()
    value = re.sub(r'_+', '_', value)
    return collapse_winrt_uint_tokens(value)


def to_camel_case(name: str) -> str:
    """Convert snake_case to camelCase."""
    parts = name.split('_')
    return parts[0] + ''.join(p.capitalize() for p in parts[1:])


def namespace_module_name(package_name: str, namespace: str) -> str:
    segments = '.'.join(to_snake_case(segment) for segment in namespace.split('.'))
    return f"{package_name}.{segments}"


def implementation_module_name(package_name: str, namespace: str, type_name: str) -> str:
    namespace_part = '__'.join(
        to_snake_case(segment) for segment in namespace.split('.')
    )
    return f"{package_name}.{namespace_part}__{to_snake_case(type_name)}"


def generated_type(package_name: str, type_name: str):
    package = importlib.import_module(package_name)
    return getattr(package, type_name)


def check_struct_identity(pkg_name, dw, moment):
    from datetime import timedelta

    def foundation(name):
        return importlib.import_module(
            implementation_module_name(pkg_name, 'Windows.Foundation', name)
        )

    date, span = foundation('DateTime'), foundation('TimeSpan')
    point, rect = foundation('Point'), foundation('Rect')
    position = point.Point(1.5, 2.5)
    assert date.unpack_date_time(date.pack_date_time(moment).to_value()) == moment
    assert point.unpack_point(point.pack_point(position).to_value()) == position
    with dw.projected_lifetime_scope():
        holder = dw.DynWinRTType.struct_type('Tests.Holder', [dw.DynWinRTType.object()])
        boxed = dw.DynWinRTValue.box_reference(
            dw.DynWinRTValue.from_u32(42), dw.DynWinRTType.u32_type()
        )
        reference = dw.DynWinRTStruct.from_fields(holder, (boxed,)).to_value()
        for unpack, value in (
            (date.unpack_date_time, span.pack_time_span(timedelta(seconds=1)).to_value()),
            (point.unpack_point, rect.pack_rect(rect.Rect(1, 2, 3, 4)).to_value()),
            (point.unpack_point, reference),
        ):
            try:
                unpack(value)
            except TypeError as error:
                if 'expected' not in str(error) or 'got' not in str(error):
                    raise
            else:
                raise AssertionError(f'{unpack.__name__} accepted a mismatched struct')
    assert reference.is_released() and boxed.is_released()


def literal_arg(val):
    """Convert a JSON value to a Python value."""
    if isinstance(val, str):
        return val
    if isinstance(val, bool):
        return val
    if isinstance(val, (int, float)):
        return val
    return val


def projected_values_equal(left, right):
    if type(left) is not type(right):
        return False
    shared_attribute = False
    for attribute in ("name", "value", "path"):
        if hasattr(left, attribute) and hasattr(right, attribute):
            shared_attribute = True
            if getattr(left, attribute) != getattr(right, attribute):
                return False
    if shared_attribute:
        return True
    if isinstance(left, (str, bytes, int, float, bool, tuple)):
        return left == right
    return True


def wrap_arg(val):
    """Wrap a Python value into a DynWinRTValue for method args."""
    import dynwinrt as dw
    if isinstance(val, str):
        return dw.DynWinRTValue.from_hstring(val)
    if isinstance(val, bool):
        return dw.DynWinRTValue.from_bool(val)
    if isinstance(val, int):
        return dw.DynWinRTValue.from_i32(val)
    if isinstance(val, float):
        return dw.DynWinRTValue.from_f64(val)
    # If it has _obj, it's already a wrapper class instance
    if hasattr(val, '_obj'):
        return val._obj
    return val


def run_isolated_apartment_check(generated_dir, package, script, marker, *args, check_teardown=True):
    env = os.environ.copy()
    parent = os.path.join(os.path.abspath(generated_dir), "src")
    env['PYTHONPATH'] = os.pathsep.join(filter(None, (parent, env.get('PYTHONPATH'))))
    env['DYNWINRT_E2E_PACKAGE_PARENT'] = parent
    if check_teardown:
        script = (
            f'sys.path.insert(0, {os.path.dirname(os.path.abspath(__file__))!r})\n'
            'from runtime_diagnostics import watch_diagnostics\n'
            'from dynwinrt import get_runtime_diagnostics\n'
            'with watch_diagnostics("winrt", get_runtime_diagnostics):\n'
            + textwrap.indent(script, '    ')
        )
    child = subprocess.run(
        [
            sys.executable, '-B', '-c',
            'import os, sys\n'
            'sys.path.insert(0, os.environ["DYNWINRT_E2E_PACKAGE_PARENT"])\n'
            + script,
            package, *args,
        ],
        capture_output=True,
        text=True,
        timeout=50,
        env=env,
        check=False,
    )
    if child.returncode:
        return (
            f'{marker}: isolated Python exited {hex(child.returncode & 0xFFFFFFFF)}: '
            f'{child.stdout} {child.stderr}'
        )
    if marker not in child.stdout:
        return f'{marker}: isolated Python omitted its success marker: {child.stdout}'
    return None


_UNSCOPED_URI_APARTMENT = r"""
import importlib
import sys
from dynwinrt import RoApartment

Uri = importlib.import_module(f'{sys.argv[1]}.windows.foundation').Uri
mode = sys.argv[2]
with RoApartment(1):
    live = Uri('https://example.com/c')
    assert live.host == 'example.com'
assert live._obj.is_released()
try:
    live.host
except RuntimeError as error:
    assert 'released' in str(error)
else:
    raise AssertionError('unscoped Uri remained callable after apartment exit')
if mode == 'del':
    del live
    print('unscoped-uri-del', flush=True)
else:
    print('unscoped-uri-shutdown', flush=True)
"""

_NONAGILE_ASYNC_APARTMENT = r"""
import asyncio
import importlib
import sys
from dynwinrt import RoApartment

DeviceInformation = importlib.import_module(
    f'{sys.argv[1]}.windows.devices.enumeration'
).DeviceInformation

async def query():
    with RoApartment(1):
        operation = DeviceInformation.find_all_async()
        devices = await operation
        assert isinstance(devices.size, int)
    assert devices._obj.is_released()
    try:
        devices.size
    except RuntimeError as error:
        assert 'released' in str(error)
    else:
        raise AssertionError('non-agile async result outlived its apartment')

asyncio.run(query())
print('nonagile-async-owner-thread', flush=True)
"""

_THREADPOOL_ASYNC_APARTMENT = r"""
import asyncio
import importlib
import sys
import threading
from dynwinrt import RoApartment

ThreadPool = importlib.import_module(f'{sys.argv[1]}.windows.system.threading').ThreadPool
mode = sys.argv[2]
started = threading.Event()
release = threading.Event()
finished = threading.Event()

def work(_action):
    started.set()
    try:
        assert release.wait(8), 'work item was not unblocked'
    finally:
        finished.set()

async def pending():
    with RoApartment(1) as apartment:
        operation = ThreadPool.run_async(work)
        task = asyncio.create_task(operation)
        assert await asyncio.to_thread(started.wait, 5)
        await asyncio.sleep(0)
        assert not task.done()
        try:
            apartment.close()
        except RuntimeError as error:
            assert 'future is pending' in str(error)
        else:
            raise AssertionError('a pending async operation closed its apartment')
        release.set()
        await task
        assert not task.cancelled() and finished.is_set()
        apartment.close()
    try:
        operation.wait()
    except RuntimeError as error:
        assert 'released' in str(error)
    else:
        raise AssertionError('async owner outlived its apartment')

if mode == 'pending':
    asyncio.run(pending())
    print('pending-async-retry', flush=True)
else:
    with RoApartment(1):
        operation = ThreadPool.run_async(work)
        assert started.wait(5)
    release.set()
    assert finished.wait(5), 'agile work was cancelled on apartment exit'
    try:
        operation.wait()
    except RuntimeError as error:
        assert 'released' in str(error)
    else:
        raise AssertionError('async owner outlived its apartment')
    print('agile-pending-work', flush=True)
"""


async def run_spec(spec: dict, generated_dir: str, pkg_name: str) -> dict:
    """Run a single test spec. Returns a result dict."""
    ns = spec['namespace']
    cls_name = spec['class']
    spec_id = spec.get('id', f"{ns}.{cls_name}")
    result = {
        'id': spec_id,
        'namespace': ns,
        'class': cls_name,
        'language': 'py',
        'checks': [],
        'pass': True,
        'error': None,
    }

    try:
        # Import the generated module as part of the package
        mod = importlib.import_module(namespace_module_name(pkg_name, ns))
        cls = getattr(mod, cls_name)

        # Instantiate
        inst_kind = spec['instantiate']['kind']
        obj = None

        if inst_kind == 'activate':
            import dynwinrt as dw
            raw = dw.DynWinRTValue.activation_factory(f'{ns}.{cls_name}').activate()
            obj = cls(raw)
        elif inst_kind == 'static_factory':
            method_name = to_snake_case(spec['instantiate']['method'])
            args = [literal_arg(a) for a in spec['instantiate'].get('args', [])]
            factory = getattr(cls, method_name)
            obj = factory(*args)
        elif inst_kind == 'constructor':
            args = [literal_arg(a) for a in spec['instantiate'].get('args', [])]
            obj = cls(*args)
        # kind == 'none': no instantiation

        # Run checks
        for check in spec.get('checks', []):
            if 'py' not in check.get('langs', ['py', 'ts']):
                continue
            check_result = await run_check(check, cls, obj, generated_dir, pkg_name, ns)
            result['checks'].append(check_result)
            if not check_result['pass']:
                result['pass'] = False

    except Exception as e:
        result['pass'] = False
        result['error'] = str(e)

    return result


async def run_check(
    check: dict,
    cls,
    obj,
    generated_dir: str,
    pkg_name: str,
    namespace: str,
) -> dict:
    """Run a single check. Returns { kind, member, pass, error }."""
    import dynwinrt as dw

    kind = check['kind']
    member = to_snake_case(check['member']) if 'member' in check else ''
    cr = {'kind': kind, 'member': member, 'pass': False, 'error': None}

    try:
        if kind == 'property_equals':
            actual = getattr(obj, member)
            expected = check['expected']
            if actual != expected:
                cr['error'] = f'expected {expected!r}, got {actual!r}'
            else:
                cr['pass'] = True

        elif kind == 'language_comprehensive':
            properties = (
                obj.language_tag,
                obj.display_name,
                obj.native_name,
                obj.script,
                obj.layout_direction,
                obj.abbreviated_name,
            )
            extension_subtags = obj.get_extension_subtags('u')
            mui_languages = cls.get_mui_compatible_language_list_from_language_tags(
                ['en-US', 'fr-FR']
            )
            static_values = (
                cls.is_well_formed('en-US'),
                cls.is_well_formed('not a language tag!'),
                cls.get_current_input_method_language_tag(),
            )
            language_module = importlib.import_module(
                implementation_module_name(
                    pkg_name, 'Windows.Globalization', 'Language'
                )
            )
            projections = [
                obj.as_interface(language_module.ILanguageExtensionSubtags),
                obj.as_interface(language_module.ILanguage2),
                obj.as_interface(language_module.ILanguage3),
            ]
            try:
                projected_values = (
                    projections[0].get_extension_subtags('u'),
                    projections[1].layout_direction,
                    projections[2].abbreviated_name,
                )
            finally:
                for projection in projections:
                    dw.release_projected(projection)
            if mui_languages is not None:
                mui_values = list(mui_languages)
                dw.release_projected(mui_languages)
            else:
                mui_values = None
            if (
                not all(value is not None for value in properties)
                or extension_subtags is None
                or static_values[0] is not True
                or static_values[1] is not False
                or not isinstance(static_values[2], str)
                or mui_values is None
                or projected_values[0] is None
            ):
                cr['error'] = (
                    f'Language API coverage failed: properties={properties!r}, '
                    f'subtags={extension_subtags!r}, static={static_values!r}, '
                    f'mui={mui_values!r}, projected={projected_values!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'ibuffer_copied_roundtrip':
            empty = cls.from_bytes(b'')
            if empty.capacity != 0 or empty.length != 0 or empty.to_bytes() != b'':
                cr['error'] = 'empty IBuffer copy round-trip failed'
                return cr

            mutable = bytearray(b'\x00\x01\x02\x00\xff\x80')
            buffer = cls.from_bytes(mutable)
            mutable[:] = b'\x09' * len(mutable)
            copied = buffer.to_bytes()
            if buffer.capacity != 6 or buffer.length != 6:
                cr['error'] = (
                    f'expected Length/Capacity 6, got '
                    f'{buffer.length}/{buffer.capacity}'
                )
                return cr
            buffer._obj.release()
            if copied != b'\x00\x01\x02\x00\xff\x80':
                cr['error'] = f'copied bytes changed after owner release: {copied!r}'
                return cr
            cr['pass'] = True

        elif kind == 'property_exists':
            _ = getattr(obj, member)
            cr['pass'] = True

        elif kind == 'method_equals':
            method = getattr(obj, member)
            args = []
            if 'args' in check:
                args = [literal_arg(a) for a in check['args']]
            elif 'args_factory' in check:
                af = check['args_factory']
                af_cls = generated_type(pkg_name, af['class'])
                af_method = getattr(af_cls, to_snake_case(af['method']))
                af_args = [literal_arg(a) for a in af.get('args', [])]
                args = [af_method(*af_args)]
            actual = method(*args)
            expected = check['expected']
            if actual != expected:
                cr['error'] = f'expected {expected!r}, got {actual!r}'
            else:
                cr['pass'] = True

        elif kind == 'method_result_contains':
            method = getattr(obj, member)
            args = [literal_arg(a) for a in check.get('args', [])]
            result_obj = method(*args)
            # Try to get a string representation
            if hasattr(result_obj, 'absolute_uri'):
                actual = result_obj.absolute_uri
            elif hasattr(result_obj, 'to_string'):
                actual = result_obj.to_string()
            else:
                actual = str(result_obj)
            if check['contains'] not in actual:
                cr['error'] = f'"{check["contains"]}" not in "{actual}"'
            else:
                cr['pass'] = True

        elif kind == 'constructor_raises_type_error':
            args = [literal_arg(a) for a in check.get('args', [])]
            try:
                cls(*args)
                cr['error'] = 'constructor unexpectedly succeeded'
            except TypeError as exc:
                expected = check.get('contains', cls.__name__)
                if expected not in str(exc):
                    cr['error'] = (
                        f'expected TypeError containing {expected!r}, got {str(exc)!r}'
                    )
                else:
                    cr['pass'] = True

        elif kind == 'method_then_property_equals':
            target = obj
            if check.get('interface_class'):
                iface_cls = generated_type(pkg_name, check['interface_class'])
                target = obj.as_interface(iface_cls)

            method = getattr(target, member)
            method(*[literal_arg(a) for a in check.get('args', [])])

            actual = obj
            for segment in check.get('property_path', []):
                actual = getattr(actual, to_snake_case(segment))
            expected = check['expected']
            if actual != expected:
                cr['error'] = f'expected {expected!r}, got {actual!r}'
            else:
                cr['pass'] = True

        elif kind == 'static_equals':
            method = getattr(cls, member)
            args = [literal_arg(a) for a in check.get('args', [])]
            actual = method(*args)
            expected = check['expected']
            if actual != expected:
                cr['error'] = f'expected {expected!r}, got {actual!r}'
            else:
                cr['pass'] = True

        elif kind == 'static_not_null':
            method = getattr(cls, member)
            args = [literal_arg(a) for a in check.get('args', [])]
            actual = method(*args)
            if actual is None:
                cr['error'] = 'returned None'
            else:
                cr['pass'] = True

        elif kind == 'property_in_range':
            actual = getattr(obj, member)
            expected_type = check.get('expected_type')
            if expected_type and type(actual).__name__ != expected_type:
                cr['error'] = (
                    f'expected type {expected_type}, '
                    f'got {type(actual).__name__}'
                )
                return cr

            min_val = check.get('min', float('-inf'))
            max_val = check.get('max', float('inf'))
            # Handle enum: extract .value if it's an IntEnum
            val = actual.value if hasattr(actual, 'value') else actual
            if not (min_val <= val <= max_val):
                cr['error'] = f'value {val} not in [{min_val}, {max_val}]'
            else:
                cr['pass'] = True

        elif kind == 'interface_cast':
            iface_cls = generated_type(pkg_name, check['interface_class'])
            casted = obj.as_interface(iface_cls)
            method_name = to_snake_case(check['method'])
            result_val = getattr(casted, method_name)
            if callable(result_val):
                result_val = result_val()
            actual = str(result_val)
            if check.get('contains') and check['contains'] not in actual:
                cr['error'] = f'"{check["contains"]}" not in "{actual}"'
            elif check.get('expected') and actual != check['expected']:
                cr['error'] = f'expected {check["expected"]!r}, got {actual!r}'
            else:
                cr['pass'] = True

        elif kind == 'as_interface_rejects_runtime_class':
            try:
                obj.as_interface(cls)
            except TypeError as error:
                expected = f'dynwinrt.project_as(obj, {cls.__name__})'
                if expected not in str(error):
                    cr['error'] = f'TypeError did not suggest {expected}: {error}'
                    return cr
            else:
                cr['error'] = 'as_interface() accepted a runtime class'
                return cr
            # Other misuse keeps the AttributeError of the from_value lookup.
            for target in (None, 42, object, obj):
                try:
                    obj.as_interface(target)
                except AttributeError:
                    continue
                except Exception as error:
                    cr['error'] = (
                        f'as_interface({target!r}) raised {type(error).__name__}, '
                        'expected AttributeError'
                    )
                    return cr
                cr['error'] = f'as_interface({target!r}) succeeded'
                return cr
            cr['pass'] = True

        elif kind == 'released_projection_error':
            reason = _RELEASED_REASON
            receiver = f'This WinRT object {reason}'
            args = [literal_arg(a) for a in check.get('args', [])]
            with dw.projected_lifetime_scope():
                scoped = cls(*args)
            released = cls(*args)
            dw.release_projected(released)
            value_released = cls(*args)
            value_released._obj.release()
            live = cls(*args)
            property_value = generated_type(pkg_name, 'PropertyValue')
            uses = (
                ('scope exit', lambda: getattr(scoped, member), receiver),
                ('release_projected', lambda: getattr(released, member), receiver),
                (
                    'DynWinRTValue.release()',
                    lambda: getattr(value_released, member),
                    receiver,
                ),
                ('interface cast', released.to_string, receiver),
                # A runtime-class parameter reaches native invoke_obj_to_bool() directly (stack-scoped QI).
                (
                    'runtime-class argument',
                    lambda: live.equals(released),
                    f'This WinRT object (argument 0 of invoke_obj_to_bool()) {reason}',
                ),
                # An Object parameter reaches the native invocation unchanged.
                (
                    'object argument',
                    lambda: property_value.create_inspectable(released),
                    f'This WinRT object (argument 0 of invoke_obj()) {reason}',
                ),
                (
                    'array element',
                    lambda: property_value.create_inspectable_array([live, released]),
                    'This WinRT object (element 1 of '
                    f'DynWinRTArray.from_values()) {reason}',
                ),
            )
            for label, use, expected in uses:
                try:
                    use()
                except RuntimeError as error:
                    if str(error) != expected:
                        cr['error'] = f'{label}: expected {expected!r}, got {str(error)!r}'
                        return cr
                else:
                    cr['error'] = f'{label}: released projection allowed a WinRT call'
                    return cr
            dw.release_projected(live)
            cr['pass'] = True

        elif kind == 'narrow_integer_overflow':
            cases = (
                ('create_uint8', (256,)),
                ('create_int16', (32768,)),
                ('create_uint16', (65536,)),
                ('create_char16', ('\U0001f600',)),
                ('create_uint16_array', ([65536],)),
                ('create_char16_array', (['\U0001f600'],)),
            )
            for method_name, args in cases:
                try:
                    getattr(cls, method_name)(*args)
                except OverflowError:
                    continue
                except Exception as error:
                    cr['error'] = (
                        f'{method_name} raised {type(error).__name__}, '
                        'expected OverflowError'
                    )
                    return cr
                cr['error'] = f'{method_name} accepted an out-of-range value'
                return cr
            cr['pass'] = True

        elif kind == 'nullable_object_array_roundtrip':
            from uuid import UUID

            uri_cls = generated_type(pkg_name, 'Uri')
            property_value_cls = generated_type(pkg_name, 'IPropertyValue')
            property_type_cls = generated_type(pkg_name, 'PropertyType')
            uri = uri_cls.create_uri('https://example.com/null-array')

            boxed = getattr(cls, member)([dw.DynWinRTValue.null_value(), uri._obj])
            if boxed is None:
                cr['error'] = 'create_inspectable_array returned None'
                return cr
            try:
                property_value = property_value_cls.from_value(boxed)
            finally:
                boxed.release()
            try:
                if property_value.type != property_type_cls.InspectableArray:
                    cr['error'] = (
                        'inspectable array reported property type '
                        f'{property_value.type!r}'
                    )
                    return cr
                if property_value.is_numeric_scalar:
                    cr['error'] = 'inspectable array reported a numeric scalar'
                    return cr
                values = property_value.get_inspectable_array()
            finally:
                dw.release_projected(property_value)

            if len(values) != 2:
                cr['error'] = f'expected 2 inspectable values, got {len(values)}'
            elif values[0] is not None:
                cr['error'] = 'null inspectable array element was not preserved'
            elif values[1] is None:
                cr['error'] = 'non-null inspectable array element became None'
            elif not isinstance(values[1], uri_cls) or values[1]._obj.identity_raw() != uri._obj.identity_raw():
                cr['error'] = 'inspectable array element lost Uri projection or COM identity'
            else:
                cr['pass'] = True
            if not cr['pass']:
                return cr

            def unused(_self):
                raise AssertionError('unexpected IPropertyValue callback')

            value_names = (
                'uint8', 'int16', 'uint16', 'int32', 'uint32', 'int64',
                'uint64', 'single', 'double', 'char16', 'boolean', 'string',
                'guid', 'date_time', 'time_span', 'point', 'size', 'rect',
            )
            callbacks = {
                f'get_{name}': unused
                for name in value_names
            }
            callbacks.update({
                f'get_{name}_array': unused
                for name in value_names
            })
            scalar_values = {
                'get_uint8': 200,
                'get_int16': -1234,
                'get_uint16': 54321,
                'get_int32': -123456,
                'get_uint32': 4_000_000_000,
                'get_int64': -5_000_000_000,
                'get_uint64': 10_000_000_000,
                'get_single': 1.25,
                'get_double': -2.5,
                'get_char16': 'Z',
                'get_boolean': True,
                'get_string': 'dynwinrt',
                'get_guid': UUID('01234567-89ab-cdef-0123-456789abcdef'),
            }
            array_values = {
                'get_uint8_array': bytes([0, 255]),
                'get_int16_array': [-1234, 2345],
                'get_uint16_array': [0, 65535],
                'get_int32_array': [1, -2],
                'get_uint32_array': [0, 4_000_000_000],
                'get_int64_array': [-5_000_000_000, 5_000_000_000],
                'get_uint64_array': [0, 10_000_000_000],
                'get_single_array': [1.25, -0.5],
                'get_double_array': [2.5, -4.0],
                'get_char16_array': ['A', 'Z'],
                'get_boolean_array': [True, False],
                'get_string_array': ['first', 'second'],
                'get_guid_array': [scalar_values['get_guid']],
            }

            def returning(value):
                return lambda _self: value

            callbacks.update({
                name: returning(value)
                for name, value in scalar_values.items()
            })
            callbacks.update({
                name: returning(value)
                for name, value in array_values.items()
            })
            callbacks.update({
                'get_type': lambda _self: property_type_cls.Int32,
                'get_is_numeric_scalar': lambda _self: True,
                'get_inspectable_array': lambda _self: [None, uri._obj],
            })
            handlers = type('PropertyValueHandlers', (), callbacks)()
            with property_value_cls.implement(handlers) as implementation:
                view = implementation.value
                if view.type != property_type_cls.Int32:
                    cr['error'] = 'implemented property value returned the wrong type'
                    return cr
                if not view.is_numeric_scalar:
                    cr['error'] = 'implemented property value was not numeric'
                    return cr
                for getter, expected in scalar_values.items():
                    actual = getattr(view, getter)()
                    if actual != expected:
                        cr['error'] = (
                            f'implemented {getter} returned {actual!r}, '
                            f'expected {expected!r}'
                        )
                        return cr
                for getter, expected in array_values.items():
                    actual = getattr(view, getter)()
                    if actual != expected:
                        cr['error'] = (
                            f'implemented {getter} returned {actual!r}, '
                            f'expected {expected!r}'
                        )
                        return cr
                values = view.get_inspectable_array()
                if len(values) != 2 or values[0] is not None:
                    cr['error'] = (
                        'implemented inspectable array did not preserve null'
                    )
                    return cr
                if values[1] is None:
                    cr['error'] = (
                        'implemented inspectable array lost its object'
                    )
                    return cr
                if not isinstance(values[1], uri_cls) or values[1]._obj.identity_raw() != uri._obj.identity_raw():
                    cr['error'] = (
                        'implemented inspectable array lost Uri projection or COM identity'
                    )
                    return cr
            cr['pass'] = True

        elif kind == 'projection_identity':
            import weakref

            iface_cls = generated_type(pkg_name, check['interface_class'])
            same_class = cls(obj._obj)
            iface_one = obj.as_interface(iface_cls)
            iface_two = iface_cls.from_value(obj._obj)

            try:
                class_ref = weakref.ref(obj)
                iface_ref = weakref.ref(iface_one)
            except TypeError as error:
                cr['error'] = f'projected wrappers must support weak references: {error}'
                return cr

            if same_class is not obj:
                cr['error'] = 'runtime-class projection did not preserve wrapper identity'
            elif iface_one is not iface_two:
                cr['error'] = 'interface projection did not preserve wrapper identity'
            elif iface_one is obj:
                cr['error'] = 'distinct projected wrapper types shared one cache entry'
            elif class_ref() is not obj or iface_ref() is not iface_one:
                cr['error'] = 'projected wrappers did not remain weak-referenceable'
            else:
                cr['pass'] = True

        elif kind == 'property_set_equals':
            set_value = check['set_value']
            setattr(obj, member, set_value)
            actual = getattr(obj, member)
            expected = check['expected']
            if actual != expected:
                cr['error'] = f'expected {expected!r}, got {actual!r}'
            else:
                cr['pass'] = True

        elif kind == 'vector_view_access':
            vec = getattr(obj, member)
            min_size = check.get('min_size', 1)
            size = vec.size
            if size < min_size:
                cr['error'] = f'vector size {size} < {min_size}'
            else:
                first = vec.get_at(0)
                if first is None:
                    cr['error'] = 'get_at(0) returned None'
                else:
                    cr['pass'] = True

        elif kind == 'vector_index_of':
            vec = getattr(obj, member)
            search_value = check.get('search_value')
            if search_value is None:
                search_value = vec.get_at(0)
            index, found = vec.index_of(search_value)
            actual = index if found else -1
            expected = check['expected_index']
            if actual != expected:
                cr['error'] = f'index_of returned {actual}, expected {expected}'
            else:
                cr['pass'] = True

        elif kind == 'vector_get_many':
            import dynwinrt as dw

            vec = getattr(obj, member)
            capacity = min(check.get('capacity', 4), vec.size)
            buffer = dw.DynWinRTArray.from_string_values([''] * capacity)
            at_end = check.get('at_end', False)
            items = vec.get_many(vec.size if at_end else 0, buffer)
            if capacity == 0:
                if len(items) != 0:
                    cr['error'] = 'zero-capacity get_many returned items'
                else:
                    cr['pass'] = True
            elif at_end and len(items) != 0:
                cr['error'] = f'get_many at Size returned {len(items)} items'
            elif not at_end and len(items) == 0:
                cr['error'] = 'get_many returned no items'
            elif not at_end and items[0] != vec.get_at(0):
                cr['error'] = f'first item {items[0]!r} does not match get_at(0)'
            else:
                cr['pass'] = True

        elif kind == 'ireference_roundtrip':
            setattr(obj, member, check['value'])
            actual = getattr(obj, member)
            if actual != check['value']:
                cr['error'] = (
                    f'native IReference roundtrip returned {actual!r}, '
                    f'expected {check["value"]!r}'
                )
                return cr

            setattr(obj, member, None)
            if getattr(obj, member) is not None:
                cr['error'] = 'setting nullable value to None did not clear it'
                return cr

            property_value_cls = generated_type(pkg_name, 'PropertyValue')
            factory = getattr(property_value_cls, to_snake_case(check['factory']))
            boxed = factory(check['compatibility_value'])

            reference_cls = generated_type(pkg_name, check['reference_class'])
            reference = reference_cls.from_value(getattr(boxed, '_obj', boxed))

            setattr(obj, member, reference)
            actual = getattr(obj, member)
            if actual != check['compatibility_value']:
                cr['error'] = (
                    f'wrapper IReference roundtrip returned {actual!r}, '
                    f'expected {check["compatibility_value"]!r}'
                )
                return cr

            # A released wrapper is neither passed nor unboxed as a null
            # reference. Generated struct IReference field setters share the
            # module's unbox helper.
            reason = _RELEASED_REASON
            released_box = factory(check['compatibility_value'])
            released = reference_cls.from_value(getattr(released_box, '_obj', released_box))
            dw.release_projected(released)
            unbox = importlib.import_module(
                f'{pkg_name}._runtime'
            )._dynwinrt_unbox_reference
            if unbox(None) is not None or unbox(reference) != check['compatibility_value']:
                cr['error'] = 'IReference unbox helper changed a null or live value'
                return cr
            for label, use, expected in (
                (
                    'argument',
                    lambda: setattr(obj, member, released),
                    f'This WinRT object (argument 0 of set_obj()) {reason}',
                ),
                ('unbox', lambda: unbox(released), f'This WinRT object {reason}'),
            ):
                try:
                    use()
                except RuntimeError as error:
                    if str(error) != expected:
                        cr['error'] = f'{label}: expected {expected!r}, got {str(error)!r}'
                        return cr
                else:
                    cr['error'] = f'{label}: a released IReference was accepted'
                    return cr
            cr['pass'] = True

        elif kind == 'struct_roundtrip':
            struct_module = check.get(
                'py_struct_module',
                to_snake_case(check['struct_class']),
            )
            struct_mod = importlib.import_module(
                f"{namespace_module_name(pkg_name, namespace)}.{struct_module}"
            )
            struct_cls = getattr(struct_mod, check['struct_class'])
            pack = getattr(struct_mod, check['pack_fn'])
            unpack = getattr(struct_mod, check['unpack_fn'])

            # Create struct instance with kwargs
            struct_obj = struct_cls(**{to_snake_case(k): v for k, v in check['struct_args'].items()})
            roundtrip = unpack(pack(struct_obj).to_value())
            if roundtrip != struct_obj:
                cr['error'] = (
                    f'struct helper roundtrip returned {roundtrip!r}, '
                    f'expected {struct_obj!r}'
                )
                return cr
            if roundtrip.__eq__(object()) is not NotImplemented:
                cr['error'] = 'struct equality accepted a different type'
                return cr
            if check['struct_class'] not in repr(roundtrip):
                cr['error'] = 'struct repr omitted the projected type name'
                return cr

            # Pass struct directly to static method (generated code handles pack internally)
            static_method = getattr(cls, to_snake_case(check['member']))
            result = static_method(struct_obj)
            if result is None:
                cr['error'] = 'static method returned None'
            else:
                # Verify struct fields
                if check.get('expected_fields'):
                    for field, expected in check['expected_fields'].items():
                        actual = getattr(struct_obj, to_snake_case(field))
                        if isinstance(expected, float):
                            if abs(actual - expected) > 0.001:
                                cr['error'] = f'field {field}: expected {expected}, got {actual}'
                                break
                        elif actual != expected:
                            cr['error'] = f'field {field}: expected {expected}, got {actual}'
                            break
                    else:
                        cr['pass'] = True
                else:
                    cr['pass'] = True

        elif kind == 'array_roundtrip':
            import dynwinrt as dw
            elem_type = check['element_type']
            values = check['values']

            # Create array using DynWinRTArray factory
            if elem_type == 'i32':
                arr = dw.DynWinRTArray.from_i32_values(values)
            elif elem_type == 'string':
                arr = dw.DynWinRTArray.from_string_values(values)
            elif elem_type == 'f64':
                arr = dw.DynWinRTArray.from_f64_values(values)
            elif elem_type == 'u8':
                arr = dw.DynWinRTArray.from_u8_values(values)
            elif elem_type == 'i64':
                arr = dw.DynWinRTArray.from_i64_values(values)
            elif elem_type == 'f32':
                arr = dw.DynWinRTArray.from_f32_values(values)
            else:
                cr['error'] = f'unsupported array element_type: {elem_type}'
                return cr

            # Pass to static method
            static_method = getattr(cls, to_snake_case(check['member']))
            result = static_method(arr)
            if result is None:
                cr['error'] = 'static method returned None for array'
            else:
                cr['pass'] = True

        elif kind == 'event_callback':
            source_method = getattr(obj, member)
            source = source_method()
            event_name = to_snake_case(check['event_name'])
            trigger = to_snake_case(check['trigger'])

            fired = [False]
            on_method = f'on_{event_name}'
            getattr(source, on_method)(lambda *args: fired.__setitem__(0, True))

            # Try direct method, fall back to IClosable cast
            if hasattr(source, trigger):
                getattr(source, trigger)()
            else:
                IClosable = generated_type(pkg_name, 'IClosable')
                IClosable.from_value(source._obj).close()

            if not fired[0]:
                cr['error'] = f'event {check["event_name"]} was not fired after {trigger}()'
            else:
                cr['pass'] = True

        elif kind == 'static_string_length':
            method = getattr(cls, to_snake_case(check['member']))
            args = [literal_arg(a) for a in check.get('args', [])]
            actual = method(*args)
            actual_str = str(actual)
            min_len = check.get('min_length', 0)
            if len(actual_str) < min_len:
                cr['error'] = f'string length {len(actual_str)} < {min_len}'
            else:
                cr['pass'] = True

        elif kind == 'static_expect_error':
            method = getattr(cls, to_snake_case(check['member']))
            args = [literal_arg(a) for a in check.get('args', [])]
            try:
                method(*args)
                cr['error'] = 'expected error but call succeeded'
            except OSError as error:
                expected_winerror = check.get('expected_winerror')
                if expected_winerror is not None and error.winerror != expected_winerror:
                    cr['error'] = (
                        f'expected winerror {expected_winerror}, '
                        f'got {error.winerror}'
                    )
                elif not isinstance(error.winerror, int):
                    cr['error'] = f'expected integer winerror, got {error.winerror!r}'
                else:
                    cr['pass'] = True
            except Exception as error:
                cr['error'] = f'expected OSError, got {type(error).__name__}: {error}'

        elif kind == 'sequence_protocol':
            sequence = obj if member == 'self' else getattr(obj, member)
            expected_size = check['expected_size']
            values = list(sequence)
            if len(sequence) != expected_size or len(values) != expected_size:
                cr['error'] = (
                    f'expected sequence size {expected_size}, '
                    f'got len={len(sequence)}, iter={len(values)}'
                )
            elif expected_size and not projected_values_equal(sequence[-1], values[-1]):
                cr['error'] = 'negative indexing returned a different value'
            elif len(sequence[:]) != len(values) or any(
                not projected_values_equal(left, right)
                for left, right in zip(sequence[:], values)
            ):
                cr['error'] = 'full slice did not match iteration'
            else:
                cr['pass'] = True

        elif kind == 'mapping_protocol':
            mapping = getattr(obj, member)
            expected_size = check['expected_size']
            snapshot = dict(mapping)
            if len(mapping) != expected_size or len(snapshot) != expected_size:
                cr['error'] = (
                    f'expected mapping size {expected_size}, '
                    f'got len={len(mapping)}, items={len(snapshot)}'
                )
            elif set(iter(mapping)) != set(snapshot):
                cr['error'] = 'mapping iteration did not yield its keys'
            else:
                key = next(iter(snapshot))
                if mapping[key] != snapshot[key]:
                    cr['error'] = 'mapping lookup disagreed with items()'
                else:
                    if 'set_key' in check:
                        mapping[check['set_key']] = check['set_value']
                        if mapping[check['set_key']] != check['set_value']:
                            cr['error'] = 'mapping assignment did not round-trip'
                            return cr
                        if mapping.get(check['set_key']) != check['set_value']:
                            cr['error'] = 'mapping get() disagreed with lookup'
                            return cr
                        missing = '__dynwinrt_missing__'
                        if mapping.get(missing, 'fallback') != 'fallback':
                            cr['error'] = 'mapping get() ignored its default'
                            return cr
                        try:
                            _ = mapping[missing]
                            cr['error'] = 'missing mapping lookup did not raise KeyError'
                            return cr
                        except KeyError:
                            pass
                        del mapping[check['set_key']]
                        if check['set_key'] in mapping:
                            cr['error'] = 'mapping deletion did not remove the key'
                            return cr
                        try:
                            del mapping[check['set_key']]
                            cr['error'] = 'missing mapping deletion did not raise KeyError'
                            return cr
                        except KeyError:
                            pass
                        view = mapping.get_view()
                        if view is None or dict(view) != dict(mapping):
                            cr['error'] = 'mapping view did not match the mutable map'
                            return cr
                        try:
                            view[check['set_key']] = check['set_value']
                            cr['error'] = 'read-only map view accepted assignment'
                            return cr
                        except TypeError:
                            pass
                    cr['pass'] = True

        elif kind == 'constructor_overload_dispatch':
            single = cls(uri='https://example.com/single')
            relative = cls(
                base_uri='https://example.com/root/',
                relative_uri='child',
            )
            mixed = cls('https://example.com/root/', relative_uri='mixed')
            if (
                single.host != 'example.com'
                or not relative.absolute_uri.endswith('/root/child')
                or not mixed.absolute_uri.endswith('/root/mixed')
            ):
                cr['error'] = 'keyword or mixed constructor overload returned wrong URI'
                return cr

            invalid_calls = [
                ((), {}),
                ((42,), {}),
                (('https://example.com', 'child', 'extra'), {}),
                (('https://example.com',), {'uri': 'https://duplicate.example'}),
                ((), {'unknown': 'https://example.com'}),
            ]
            for args, kwargs in invalid_calls:
                try:
                    cls(*args, **kwargs)
                    cr['error'] = (
                        f'invalid constructor unexpectedly accepted args={args!r}, '
                        f'kwargs={kwargs!r}'
                    )
                    return cr
                except TypeError:
                    pass
            cr['pass'] = True

        elif kind == 'value_set_mapping':
            property_value_cls = generated_type(pkg_name, 'PropertyValue')
            first = property_value_cls.create_string('first')
            second = property_value_cls.create_int32(2)
            first_raw = getattr(first, '_obj', first)
            second_raw = getattr(second, '_obj', second)

            if len(obj) != 0 or obj.size != 0:
                cr['error'] = 'new ValueSet was not empty'
                return cr
            if obj.insert('first', first_raw):
                cr['error'] = 'first ValueSet insert reported replacement'
                return cr
            obj['second'] = second
            if len(obj) != 2 or not obj.has_key('first') or 'second' not in obj:
                cr['error'] = 'ValueSet insertion or membership failed'
                return cr
            first_lookup = obj.lookup('first')
            second_lookup = obj['second']
            if first_lookup.is_null() or second_lookup.is_null():
                cr['error'] = 'ValueSet lookup returned null'
                return cr
            if (
                first_lookup.identity_raw() != first_raw.identity_raw()
                or second_lookup.identity_raw() != second_raw.identity_raw()
            ):
                cr['error'] = 'ValueSet payloads did not round-trip'
                return cr

            view = obj.get_view()
            if view is None or len(view) != 2 or set(view) != {'first', 'second'}:
                cr['error'] = 'ValueSet view did not preserve entries'
                return cr

            try:
                _ = obj['missing']
                cr['error'] = 'missing ValueSet lookup did not raise KeyError'
                return cr
            except KeyError:
                pass
            try:
                del obj['missing']
                cr['error'] = 'missing ValueSet deletion did not raise KeyError'
                return cr
            except KeyError:
                pass

            del obj['first']
            if obj.has_key('first') or len(obj) != 1:
                cr['error'] = 'ValueSet deletion failed'
                return cr
            obj.clear()
            if len(obj) != 0 or list(obj):
                cr['error'] = 'ValueSet clear failed'
                return cr
            cr['pass'] = True

        elif kind == 'value_set_event_lifecycle':
            import dynwinrt as dw

            counts = {'on': 0, 'subscribe': 0, 'once': 0}

            def increment(name):
                def callback(*_args):
                    counts[name] += 1
                return callback

            token = obj.on_map_changed(increment('on'))
            unsubscribe = obj.subscribe_map_changed(increment('subscribe'))
            obj.once_map_changed(increment('once'))
            property_value_cls = generated_type(pkg_name, 'PropertyValue')

            obj['first-event'] = property_value_cls.create_int32(1)
            obj['second-event'] = property_value_cls.create_int32(2)
            if counts != {'on': 2, 'subscribe': 2, 'once': 1}:
                cr['error'] = f'event lifecycle counts were wrong: {counts!r}'
                return cr

            obj.off_map_changed(token)
            unsubscribe()
            unsubscribe()
            obj['after-unsubscribe'] = property_value_cls.create_int32(3)
            if counts != {'on': 2, 'subscribe': 2, 'once': 1}:
                cr['error'] = f'event unsubscribe was ineffective: {counts!r}'
                return cr

            errors = []
            previous_hook = sys.unraisablehook
            sys.unraisablehook = errors.append

            def fail(*_args):
                raise RuntimeError('ValueSet callback failed')

            failing_token = obj.on_map_changed(fail)
            try:
                try:
                    obj['callback-error'] = property_value_cls.create_int32(4)
                except OSError:
                    pass
            finally:
                sys.unraisablehook = previous_hook
                obj.off_map_changed(failing_token)

            if (
                len(errors) != 1
                or 'ValueSet callback failed' not in str(errors[0].exc_value)
            ):
                cr['error'] = (
                    'event callback failure was not reported through '
                    f'sys.unraisablehook: {errors!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'map_changed_event_projection':
            from collections.abc import Callable
            from typing import get_type_hints

            key = check['set_key']
            sender_type = generated_type(pkg_name, check['expected_type'])
            args_type = generated_type(pkg_name, 'IMapChangedEventArgs_String')
            change_type = generated_type(pkg_name, 'CollectionChange')
            on_hints = get_type_hints(getattr(obj, f'on_{member}'))
            once_hints = get_type_hints(getattr(obj, f'once_{member}'))
            expected_callback = (
                Callable[..., object]
                | dw.DynWinRTValue
                | dw.DynWinRtDelegate
            )
            if on_hints != {'callback': expected_callback}:
                cr['error'] = f'on_{member} runtime hints were {on_hints!r}'
                return cr
            if once_hints != {'callback': Callable[..., object]}:
                cr['error'] = (
                    f'once_{member} runtime hints were {once_hints!r}'
                )
                return cr

            def box(value):
                if isinstance(value, str):
                    return value
                return generated_type(pkg_name, 'PropertyValue').create_int32(value)

            def same_value(actual, expected):
                if isinstance(expected, str):
                    return actual == expected
                expected = getattr(expected, '_obj', expected)
                return (
                    isinstance(actual, dw.DynWinRTValue)
                    and actual.identity_raw() == expected.identity_raw()
                )

            first, second = (box(value) for value in check['values'])
            observed = []

            def handler(sender, args):
                change = args.collection_change
                observed.append((
                    sender,
                    args,
                    change,
                    args.key,
                    len(sender),
                    key in sender,
                    None if change == change_type.ItemRemoved else sender[key],
                ))

            once_changes = []
            token_keys = []
            unsubscribe = getattr(obj, f'subscribe_{member}')(handler)
            getattr(obj, f'once_{member}')(
                lambda _sender, args: once_changes.append(args.collection_change)
            )
            token = getattr(obj, f'on_{member}')(
                lambda _sender, args: token_keys.append(args.key)
            )
            obj[key] = first
            obj[key] = second
            del obj[key]
            getattr(obj, f'off_{member}')(token)
            unsubscribe()
            unsubscribe()
            obj[key] = first
            del obj[key]

            expected = [
                (change_type.ItemInserted, 1, True, first),
                (change_type.ItemChanged, 1, True, second),
                (change_type.ItemRemoved, 0, False, None),
            ]
            if len(observed) != len(expected):
                cr['error'] = f'expected {len(expected)} map changes, got {len(observed)}'
                return cr
            for (sender, args, change, changed_key, size, present, value), (
                expected_change, expected_size, expected_present, expected_value
            ) in zip(observed, expected):
                if not isinstance(sender, sender_type):
                    cr['error'] = f'sender was {type(sender).__name__}, not {sender_type.__name__}'
                    return cr
                if not isinstance(args, args_type):
                    cr['error'] = f'args were {type(args).__name__}, not {args_type.__name__}'
                    return cr
                if not isinstance(change, change_type) or change != expected_change:
                    cr['error'] = f'expected {expected_change!r}, got {change!r}'
                    return cr
                if changed_key != key:
                    cr['error'] = f'expected changed key {key!r}, got {changed_key!r}'
                    return cr
                if size != expected_size or present != expected_present:
                    cr['error'] = (
                        f'{expected_change.name}: sender had size {size} and '
                        f'membership {present}'
                    )
                    return cr
                if expected_value is not None and not same_value(value, expected_value):
                    cr['error'] = f'{expected_change.name}: sender[{key!r}] was {value!r}'
                    return cr
            if check['expected_type'] == 'IObservableMap_String_String':
                try:
                    dw.values.object_value_view(observed[0][0])
                except TypeError as error:
                    if 'not a WinRT map with Object values' not in str(error):
                        cr['error'] = f'StringMap observable sender: {error}'
                        return cr
                else:
                    cr['error'] = 'a StringMap observable sender was accepted as an Object map'
                    return cr
            if once_changes != [change_type.ItemInserted]:
                cr['error'] = f'once handler observed {once_changes!r}'
            elif token_keys != [key, key, key]:
                cr['error'] = f'token handler observed {token_keys!r}'
            else:
                collection_namespace = importlib.import_module(
                    namespace_module_name(
                        pkg_name, 'Windows.Foundation.Collections'
                    )
                )
                suffix = check['expected_type'].removeprefix(
                    'IObservableMap_'
                )
                delegate = dw.DynWinRtDelegate.create(
                    getattr(
                        collection_namespace,
                        f'IID_MapChangedEventHandler_{suffix}',
                    ),
                    getattr(
                        collection_namespace,
                        f'MapChangedEventHandler_{suffix}_PARAM_TYPES',
                    ),
                    lambda *args: raw_events.append(args),
                )
                raw_events = []
                raw_value = delegate.to_value()
                native_token = getattr(obj, f'on_{member}')(delegate)
                native_unsubscribe = getattr(obj, f'subscribe_{member}')(
                    raw_value
                )
                for native in (delegate, raw_value):
                    try:
                        getattr(obj, f'once_{member}')(native)
                    except TypeError as error:
                        expected_error = (
                            f'once_{member} requires a Python callable; '
                            f'use on_{member} or subscribe_{member} '
                            'for native delegates'
                        )
                        if str(error) != expected_error:
                            cr['error'] = (
                                'native once rejection was unclear: '
                                f'{error}'
                            )
                            return cr
                    else:
                        cr['error'] = (
                            f'once_{member} accepted a native delegate'
                        )
                        return cr
                obj[key] = second
                getattr(obj, f'off_{member}')(native_token)
                native_unsubscribe()
                native_unsubscribe()
                del obj[key]
                raw_value.release()
                if len(raw_events) != 2 or any(
                    len(args) != 2
                    or not all(
                        isinstance(arg, dw.DynWinRTValue)
                        for arg in args
                    )
                    for args in raw_events
                ):
                    cr['error'] = (
                        'native MapChanged delegate did not receive raw '
                        f'values: {raw_events!r}'
                    )
                    return cr

                # Project callback arguments outside the subscription-time
                # lifetime scope. Ephemeral events must not accumulate native
                # refs there, while a retained argument remains owned and
                # usable after the scope closes.
                if check['expected_type'] == 'IObservableMap_String_String':
                    retained = []

                    def retain_first(sender, args):
                        if not retained:
                            retained.append((sender, args))

                    with dw.projected_lifetime_scope() as scope:
                        before = len(scope._registry)
                        scoped_unsubscribe = getattr(
                            obj, f'subscribe_{member}'
                        )(retain_first)
                        for index in range(1000):
                            obj[key] = (
                                check['values'][index % len(check['values'])]
                            )
                        scoped_unsubscribe()
                        growth = len(scope._registry) - before
                    if growth != 0:
                        cr['error'] = (
                            'callback projections accumulated '
                            f'{growth} native refs in the active scope'
                        )
                        return cr
                    retained_sender, retained_args = retained[0]
                    if (
                        retained_args.key != key
                        or retained_sender[key] != check['values'][-1]
                    ):
                        cr['error'] = (
                            'retained callback arguments were invalid after '
                            'the lifetime scope closed'
                        )
                        return cr
                    dw.release_projected(retained_args)
                    dw.release_projected(retained_sender)
                    del obj[key]
                elif check['expected_type'] == 'IObservableMap_String_Object':
                    null_events = []

                    def observe_null(sender, args):
                        if args.collection_change == change_type.ItemInserted:
                            null_events.append((sender, args, sender['null-element']))

                    null_token = obj.on_map_changed(observe_null)
                    try:
                        obj['null-element'] = dw.DynWinRTValue.null_value()
                    finally:
                        obj.off_map_changed(null_token)
                    if (
                        len(null_events) != 1
                        or not isinstance(null_events[0][0], sender_type)
                        or not isinstance(null_events[0][1], args_type)
                        or null_events[0][1].key != 'null-element'
                        or null_events[0][2] is not None
                    ):
                        cr['error'] = (
                            'nullable map element was not visible through the '
                            f'projected callback sender: {null_events!r}'
                        )
                        return cr
                    dw.release_projected(null_events[0][1])
                    dw.release_projected(null_events[0][0])
                    del obj['null-element']
                if cls.__name__ == 'PropertySet':
                    for mode in (dw.RO_INIT_SINGLETHREADED, dw.RO_INIT_MULTITHREADED):
                        child = subprocess.run(
                            [
                                sys.executable, '-I',
                                os.path.join(os.path.dirname(__file__), 'py_async_events.py'),
                                '--generated', generated_dir, '--mode', str(mode),
                            ],
                            capture_output=True, text=True, timeout=60, check=False,
                        )
                        if child.returncode or f'PASS async-events apartment={mode}' not in child.stdout:
                            cr['error'] = (
                                f'async-events apartment={mode} failed with '
                                f'0x{child.returncode & 0xffffffff:08X}: '
                                f'{child.stdout} {child.stderr}'
                            )
                            return cr
                    runner = os.path.join(
                        os.path.dirname(__file__), 'py_apartment_reentrancy.py'
                    )
                    for mode in (dw.RO_INIT_SINGLETHREADED, dw.RO_INIT_MULTITHREADED):
                        for scenario in (
                            'close', 'exit', 'nested', 'manual', 'pending',
                            'drop', 'pending_error', 'exception',
                            'foreign_enter', 'foreign_close', 'foreign_exit',
                            'foreign_manual', 'foreign_drop',
                            'cleanup_retry', 'cleanup_recover',
                        ):
                            try:
                                child = subprocess.run(
                                    [
                                        sys.executable, '-I', runner,
                                        '--generated', generated_dir,
                                        '--mode', str(mode),
                                        '--scenario', scenario,
                                    ],
                                    capture_output=True, text=True,
                                    timeout=30, check=False,
                                )
                            except subprocess.TimeoutExpired as error:
                                cr['error'] = (
                                    f'{scenario} apartment={mode} timed out in '
                                    f'a native callback: {error}'
                                )
                                return cr
                            if (
                                child.returncode
                                or f'PASS {scenario} apartment={mode}' not in child.stdout
                            ):
                                cr['error'] = (
                                    f'{scenario} apartment={mode} failed with '
                                    f'0x{child.returncode & 0xffffffff:08X}: '
                                    f'{child.stdout} {child.stderr}'
                                )
                                return cr
                            if (
                                scenario == 'foreign_drop'
                                and 'RoApartment was dropped on a different OS thread'
                                not in child.stderr
                            ):
                                cr['error'] = (
                                    f'{scenario} apartment={mode} did not report the '
                                    f'foreign drop: {child.stderr!r}'
                                )
                                return cr
                            if (
                                scenario == 'drop'
                                and 'RoApartment was dropped during a synchronous native callback'
                                not in child.stderr
                            ):
                                cr['error'] = (
                                    f'{scenario} apartment={mode} did not report the '
                                    f'pending drop: {child.stderr!r}'
                                )
                                return cr
                cr['pass'] = True

        elif kind == 'work_item_callback_passthrough':
            run_async = getattr(cls, member)
            priority_type = generated_type(pkg_name, 'WorkItemPriority')
            options_type = generated_type(pkg_name, 'WorkItemOptions')
            priority = priority_type.Normal
            options = options_type.TimeSliced
            with_priority = cls.run_with_priority_async
            with_options = cls.run_with_priority_and_options_async
            received = []
            await run_async(received.append)
            await with_priority(received.append, priority)
            await with_options(received.append, priority, options)
            if len(received) != 3:
                cr['error'] = f'work item ran {len(received)} times'
                return cr
            if not all(isinstance(value, dw.DynWinRTValue) for value in received):
                cr['error'] = (
                    'work item callables did not receive raw IAsyncAction values: '
                    f'{received!r}'
                )
                return cr

            invalid_calls = [
                ((received.append, priority), {}),
                ((received.append, priority, options), {}),
                ((received.append,), {'priority': priority}),
                ((received.append,), {'priority': priority, 'options': options}),
                ((), {'handler': received.append, 'priority': priority}),
                (
                    (),
                    {
                        'handler': received.append,
                        'priority': priority,
                        'options': options,
                    },
                ),
            ]
            for args, kwargs in invalid_calls:
                try:
                    run_async(*args, **kwargs)
                except TypeError:
                    pass
                else:
                    cr['error'] = (
                        'run_async accepted a priority/options call shape: '
                        f'args={args!r}, kwargs={kwargs!r}'
                    )
                    return cr

            threading_namespace = importlib.import_module(
                namespace_module_name(pkg_name, 'Windows.System.Threading')
            )
            native_received = []
            delegate = dw.DynWinRtDelegate.create(
                threading_namespace.IID_WorkItemHandler,
                threading_namespace.WorkItemHandler_PARAM_TYPES,
                native_received.append,
            )
            await run_async(delegate)
            await with_priority(delegate, priority)
            await with_options(delegate, priority, options)
            raw_value = delegate.to_value()
            await run_async(raw_value)
            await with_priority(raw_value, priority)
            await with_options(raw_value, priority, options)
            raw_value.release()
            if len(native_received) != 6 or not all(
                isinstance(value, dw.DynWinRTValue)
                for value in native_received
            ):
                cr['error'] = (
                    'native work-item delegate did not pass through: '
                    f'{native_received!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'preallocated_work_item_callback':
            threading_namespace = importlib.import_module(
                namespace_module_name(pkg_name, 'Windows.System.Threading')
            )
            with dw.projected_lifetime_scope():
                received = []
                work = cls(received.append)
                await getattr(work, member)()
                native_received = []
                delegate = dw.DynWinRtDelegate.create(
                    threading_namespace.IID_WorkItemHandler,
                    threading_namespace.WorkItemHandler_PARAM_TYPES,
                    native_received.append,
                )
                native_work = cls(delegate)
                await getattr(native_work, member)()
                if (
                    len(received) != 1
                    or not isinstance(received[0], dw.DynWinRTValue)
                    or len(native_received) != 1
                    or not isinstance(native_received[0], dw.DynWinRTValue)
                ):
                    cr['error'] = (
                        'constructor delegate did not receive raw async values: '
                        f'callable={received!r}, native={native_received!r}'
                    )
                    return cr
                try:
                    cls(42)
                except TypeError as error:
                    if 'No matching constructor for PreallocatedWorkItem' not in str(error):
                        cr['error'] = f'unexpected constructor error: {error}'
                        return cr
                else:
                    cr['error'] = 'invalid constructor delegate was accepted'
                    return cr
            cr['pass'] = True

        elif kind == 'static_event_native_delegate_passthrough':
            gaming_namespace = importlib.import_module(
                namespace_module_name(pkg_name, 'Windows.Gaming.Input')
            )
            foundation_namespace = importlib.import_module(
                namespace_module_name(pkg_name, 'Windows.Foundation')
            )
            delegate = dw.DynWinRtDelegate.create(
                foundation_namespace.IID_EventHandler_Gamepad,
                foundation_namespace.EventHandler_Gamepad_PARAM_TYPES,
                lambda *_args: None,
            )
            add = getattr(cls, f'add_{member}')
            remove = getattr(cls, f'remove_{member}')
            token = add(delegate)
            remove(token)
            raw_value = delegate.to_value()
            token = add(raw_value)
            remove(token)
            raw_value.release()
            removed_token = cls.add_gamepad_removed(delegate)
            cls.remove_gamepad_removed(removed_token)
            gamepads = cls.get_gamepads()

            reading_type = generated_type(pkg_name, 'GamepadReading')
            reading = reading_type(timestamp=7, left_trigger=0.5)
            same_reading = reading_type(timestamp=7, left_trigger=0.5)
            vibration_type = generated_type(pkg_name, 'GamepadVibration')
            vibration = vibration_type(left_motor=0.25, right_motor=0.75)
            same_vibration = vibration_type(
                left_motor=0.25, right_motor=0.75
            )
            # Keep the namespace module import live: it is also the intended
            # public home of the Gamepad static event.
            if cls is not gaming_namespace.Gamepad:
                cr['error'] = 'Gamepad namespace export was inconsistent'
            elif gamepads is None:
                cr['error'] = 'Gamepad.gamepads returned null'
            elif reading != same_reading or 'timestamp=7' not in repr(reading):
                cr['error'] = 'GamepadReading value semantics failed'
            elif (
                vibration != same_vibration
                or 'left_motor=0.25' not in repr(vibration)
            ):
                cr['error'] = 'GamepadVibration value semantics failed'
            else:
                cr['pass'] = True

        elif kind == 'timer_callback_projection':
            from datetime import timedelta

            delay = timedelta(milliseconds=10)
            fired = threading.Event()
            received = []

            def elapsed(timer):
                received.append((timer, timer.delay))
                fired.set()

            timer = getattr(cls, member)(elapsed, delay)
            if not fired.wait(10):
                cr['error'] = 'timer handler was not invoked'
            elif not isinstance(received[0][0], cls):
                cr['error'] = f'timer handler received {type(received[0][0]).__name__}'
            elif received[0][0]._obj.identity_raw() != timer._obj.identity_raw():
                cr['error'] = 'timer handler received a different timer'
            elif received[0][1] != delay:
                cr['error'] = f'timer delay was {received[0][1]!r}'
            else:
                cr['pass'] = True

        elif kind == 'mutable_sequence_protocol':
            sequence = getattr(obj, member)
            values = check['set_value']
            sequence.extend(values)
            if list(sequence) != values:
                cr['error'] = f'extend mismatch: {list(sequence)!r}'
            else:
                sequence[0] = values[-1]
                sequence.insert(-100, values[0])
                del sequence[2:]
                expected = [values[0], values[-1]]
                if list(sequence) != expected:
                    cr['error'] = (
                        f'mutable sequence operations expected {expected!r}, '
                        f'got {list(sequence)!r}'
                    )
                else:
                    sequence[:] = values
                    sequence[1:2] = ['.bmp', '.webp']
                    if list(sequence) != [
                        values[0],
                        '.bmp',
                        '.webp',
                        values[2],
                    ]:
                        cr['error'] = (
                            f'slice assignment failed: {list(sequence)!r}'
                        )
                        return cr
                    for operation in (
                        lambda: sequence[len(sequence)],
                        lambda: sequence.__setitem__(len(sequence), '.bad'),
                        lambda: sequence.__delitem__(len(sequence)),
                    ):
                        try:
                            operation()
                            cr['error'] = (
                                'out-of-range sequence operation succeeded'
                            )
                            return cr
                        except IndexError:
                            pass
                    view_mode = obj.view_mode
                    settings_identifier = obj.settings_identifier
                    suggested_start_location = obj.suggested_start_location
                    commit_button_text = obj.commit_button_text
                    obj.view_mode = view_mode
                    obj.settings_identifier = 'dynwinrt-e2e'
                    obj.settings_identifier = settings_identifier
                    obj.suggested_start_location = suggested_start_location
                    obj.commit_button_text = 'Open'
                    obj.commit_button_text = commit_button_text
                    picker_module = importlib.import_module(
                        implementation_module_name(
                            pkg_name,
                            'Windows.Storage.Pickers',
                            'FileOpenPicker',
                        )
                    )
                    picker_interfaces = [
                        obj.as_interface(picker_module.IFileOpenPicker2),
                        obj.as_interface(
                            picker_module.IFileOpenPickerWithOperationId
                        ),
                        obj.as_interface(picker_module.IFileOpenPicker3),
                    ]
                    try:
                        _ = picker_interfaces[0].continuation_data
                        _ = picker_interfaces[2].user
                    finally:
                        for projected in picker_interfaces:
                            dw.release_projected(projected)
                    cr['pass'] = True

        elif kind == 'datetime_roundtrip':
            from datetime import datetime, timezone

            value = datetime(2024, 1, 2, 3, 4, 5, 678901, tzinfo=timezone.utc)
            getattr(obj, f'set_{member}')(value)
            actual = getattr(obj, f'get_{member}')()
            if actual != value:
                cr['error'] = f'expected {value!r}, got {actual!r}'
            else:
                cr['pass'] = True

        elif kind == 'static_uuid_roundtrip':
            from uuid import UUID

            actual = getattr(cls, member)()
            if not isinstance(actual, UUID):
                cr['error'] = f'expected UUID, got {type(actual).__name__}'
            else:
                cr['pass'] = True

        elif kind == 'static_uuid_input':
            from uuid import uuid4

            actual = getattr(cls, member)(uuid4())
            if actual is None:
                cr['error'] = 'UUID input returned None'
            else:
                cr['pass'] = True

        elif kind == 'static_bytes_input':
            actual = getattr(cls, member)(bytes([0, 1, 127, 255]))
            if actual is None:
                cr['error'] = 'bytes input returned None'
            else:
                cr['pass'] = True

        elif kind == 'static_sequence_input':
            actual = getattr(cls, member)([1, 2, 3])
            if actual is None:
                cr['error'] = 'sequence input returned None'
            else:
                cr['pass'] = True

        elif kind == 'memory_buffer_memoryview':
            from dynwinrt import DynWinRTArray, DynWinRTType

            IClosable = generated_type(pkg_name, 'IClosable')
            IMemoryBuffer = generated_type(pkg_name, 'IMemoryBuffer')
            mem = cls(64)
            try:
                with memoryview(mem) as mv:
                    if mv.readonly or mv.format != 'B' or len(mv) != 64:
                        cr['error'] = f'unexpected MemoryBuffer view metadata: readonly={mv.readonly}, format={mv.format}, len={len(mv)}'
                        return cr
                    mv[:8] = b'DYNWINRT'
                    try:
                        mem.close()
                        cr['error'] = 'MemoryBuffer.close() succeeded while memoryview was active'
                        return cr
                    except BufferError:
                        pass

                ref = mem.create_reference()
                try:
                    mv_ref = memoryview(ref)
                    if bytes(mv_ref[:8]) != b'DYNWINRT':
                        mv_ref.release()
                        cr['error'] = f'reference view did not see MemoryBuffer writes: {bytes(mv_ref[:8])!r}'
                        return cr
                    mv_ref[8:12] = b'ZERO'
                    arr = DynWinRTArray.from_buffer(mv_ref[:12], DynWinRTType.u8_type())
                    with memoryview(arr) as arr_mv:
                        if not arr_mv.readonly or bytes(arr_mv) != b'DYNWINRTZERO':
                            mv_ref.release()
                            cr['error'] = f'DynWinRTArray buffer round-trip failed: {bytes(arr_mv)!r}'
                            return cr
                    try:
                        ref.close()
                        mv_ref.release()
                        cr['error'] = 'IMemoryBufferReference.close() succeeded while memoryview was active'
                        return cr
                    except BufferError:
                        pass
                    try:
                        mem.close()
                        mv_ref.release()
                        cr['error'] = 'parent MemoryBuffer.close() succeeded while child ref memoryview was active'
                        return cr
                    except BufferError:
                        pass
                    try:
                        IClosable.from_value(ref._obj).close()
                        mv_ref.release()
                        cr['error'] = 'IClosable.close() alias succeeded while memoryview was active'
                        return cr
                    except BufferError:
                        pass
                    mv_ref.release()
                finally:
                    ref.close()

                with memoryview(mem.as_interface(IMemoryBuffer)) as iface_mv:
                    if bytes(iface_mv[:12]) != b'DYNWINRTZERO':
                        cr['error'] = f'IMemoryBuffer view did not observe reference writes: {bytes(iface_mv[:12])!r}'
                        return cr
            finally:
                mem.close()

            with cls(0) as zero_mem:
                with memoryview(zero_mem) as zero_mv:
                    if len(zero_mv) != 0 or bytes(zero_mv) != b'':
                        cr['error'] = f'zero-length MemoryBuffer view failed: len={len(zero_mv)}'
                        return cr
            cr['pass'] = True

        elif kind == 'closable_context':
            resource = cls(*[literal_arg(value) for value in check.get('args', [])])
            with resource as entered:
                if entered is not resource:
                    cr['error'] = '__enter__ returned a different object'
                    return cr
            resource.close()
            try:
                resource.__enter__()
                cr['error'] = 'closed object allowed context re-entry'
            except RuntimeError:
                if hasattr(resource, 'create_reference'):
                    from dynwinrt import release_projected

                    release_projected(resource)
                    try:
                        resource.create_reference()
                        cr['error'] = 'released object allowed a WinRT method call'
                        return cr
                    except (OSError, RuntimeError):
                        pass
                cr['pass'] = True

        elif kind == 'cross_class_chain':
            saved = {}
            chain_ok = True
            for step in check['steps']:
                step_cls_name = step['class']
                step_cls = generated_type(pkg_name, step_cls_name)
                step_method = getattr(step_cls, to_snake_case(step['method']))

                # Build args: literal or refs to saved values
                step_args = []
                for a in step.get('args', []):
                    step_args.append(literal_arg(a))
                for ref in step.get('args_refs', []):
                    step_args.append(saved[ref])

                result = step_method(*step_args)

                if 'save_as' in step:
                    saved[step['save_as']] = result
                if 'expected' in step:
                    actual = str(result) if not isinstance(result, (int, float, bool)) else result
                    if actual != step['expected']:
                        cr['error'] = f'{step["method"]}: expected {step["expected"]!r}, got {actual!r}'
                        chain_ok = False
                        break
            if chain_ok:
                cr['pass'] = True

        elif kind == 'async_memory_roundtrip':
            import dynwinrt as dw
            from dynwinrt.dynwinrt import _DynWinRTAsync

            write_val = check.get('write_value', 42)
            stream = cls.create() if hasattr(cls, 'create') else cls.create_default()

            writer_cls = generated_type(pkg_name, 'DataWriter')
            reader_cls = generated_type(pkg_name, 'DataReader')
            writer_mod = importlib.import_module(
                implementation_module_name(
                    pkg_name, 'Windows.Storage.Streams', 'DataWriter'
                )
            )

            writer = writer_cls.create_data_writer(stream.get_output_stream_at(0))
            writer.write_int32(write_val)
            store_op = writer.store_async()
            if not inspect.isawaitable(store_op):
                cr['error'] = 'store_async() did not return an awaitable'
                return cr
            if not asyncio.iscoroutine(store_op):
                cr['error'] = 'store_async() did not return a coroutine'
                return cr
            stored = await asyncio.create_task(store_op)
            stored_again = await store_op
            try:
                await asyncio.create_task(store_op)
                cr['error'] = 'completed async operation was accepted by create_task twice'
                return cr
            except RuntimeError as error:
                if 'cannot reuse already awaited WinRT async coroutine' not in str(error):
                    cr['error'] = f'unexpected repeated create_task error: {error}'
                    return cr

            writer.write_int32(write_val)
            grouped_op = writer.store_async()
            async with asyncio.TaskGroup() as group:
                grouped_task = group.create_task(grouped_op)
            grouped = grouped_task.result()

            stream.seek(0)
            reader = reader_cls.create_data_reader(stream.get_input_stream_at(0))
            loaded = await reader.load_async(4)
            read_val = reader.read_int32()

            def blocking_store():
                import dynwinrt as dw

                dw.ro_initialize(1)
                try:
                    blocking_stream = (
                        cls.create() if hasattr(cls, 'create') else cls.create_default()
                    )
                    blocking_writer = writer_cls.create_data_writer(
                        blocking_stream.get_output_stream_at(0)
                    )
                    blocking_writer.write_int32(write_val)
                    return blocking_writer.store_async().wait()
                finally:
                    dw.ro_uninitialize()

            blocked = await asyncio.get_running_loop().run_in_executor(
                None, blocking_store
            )

            conversion_threads = []
            loop_thread = threading.get_ident()
            conversion_stream = (
                cls.create() if hasattr(cls, 'create') else cls.create_default()
            )
            conversion_writer = writer_cls.create_data_writer(
                conversion_stream.get_output_stream_at(0)
            )
            conversion_writer.write_int32(write_val)
            raw_store = writer_mod._IDataWriter.method_by_name('StoreAsync').invoke(
                conversion_writer._obj, []
            )

            def convert_store_result(value):
                conversion_threads.append(threading.get_ident())
                return value.to_number()

            converted = await _DynWinRTAsync(raw_store, convert_store_result)

            failing_stream = (
                cls.create() if hasattr(cls, 'create') else cls.create_default()
            )
            failing_writer = writer_cls.create_data_writer(
                failing_stream.get_output_stream_at(0)
            )
            failing_writer.write_int32(write_val)
            raw_failing_store = writer_mod._IDataWriter.method_by_name(
                'StoreAsync'
            ).invoke(failing_writer._obj, [])

            def reject_store_result(_value):
                raise ValueError('async result conversion failed')

            try:
                await _DynWinRTAsync(raw_failing_store, reject_store_result)
                cr['error'] = 'async result converter failure was not propagated'
                return cr
            except ValueError as error:
                if str(error) != 'async result conversion failed':
                    cr['error'] = f'unexpected async conversion error: {error}'
                    return cr

            release_stream = (
                cls.create() if hasattr(cls, 'create') else cls.create_default()
            )
            release_writer = writer_cls.create_data_writer(
                release_stream.get_output_stream_at(0)
            )
            release_writer.write_int32(write_val)
            released_operation = release_writer.store_async()
            await released_operation
            released_operation.release()
            released_operation.release()
            for action in (
                lambda: released_operation.wait(),
                lambda: released_operation.cancel(),
            ):
                try:
                    action()
                    cr['error'] = 'released async operation accepted an operation'
                    return cr
                except RuntimeError as error:
                    if 'has been released' not in str(error):
                        cr['error'] = (
                            f'unexpected released operation error: {error}'
                        )
                        return cr
            try:
                await released_operation
                cr['error'] = 'released async operation remained awaitable'
                return cr
            except RuntimeError as error:
                if 'has been released' not in str(error):
                    cr['error'] = f'unexpected released await error: {error}'
                    return cr

            buffer_cls = generated_type(pkg_name, 'Buffer')
            progress_buffer = buffer_cls.create(1024 * 1024)
            progress_buffer.length = progress_buffer.capacity
            progress = []
            write_op = stream.get_output_stream_at(stream.size).write_async(progress_buffer)
            write_op.progress(progress.append)
            written = await write_op
            await asyncio.sleep(0)
            progress_errors = []

            def progress_without_loop():
                try:
                    write_op.progress(lambda _value: None)
                except RuntimeError as error:
                    progress_errors.append(str(error))

            await asyncio.get_running_loop().run_in_executor(
                None, progress_without_loop
            )
            if (
                progress_errors
                != ['progress() requires a running asyncio event loop']
            ):
                cr['error'] = (
                    'progress() without an event loop returned an unexpected '
                    f'error: {progress_errors!r}'
                )
                return cr

            if (
                stored < 4
                or stored_again != stored
                or grouped < 4
                or loaded < 4
                or blocked < 4
                or read_val != write_val
                or converted < 4
                or conversion_threads != [loop_thread]
                or written != progress_buffer.length
                or not all(isinstance(value, int) for value in progress)
            ):
                cr['error'] = (
                    f'async roundtrip failed: stored={stored}, stored_again={stored_again}, '
                    f'loaded={loaded}, blocked={blocked}, converted={converted}, '
                    f'conversion_threads={conversion_threads}, loop_thread={loop_thread}, '
                    f'written={written}, '
                    f'progress={progress!r}, wrote {write_val}, read {read_val}'
                )
            else:
                cr['pass'] = True

        elif kind == 'data_stream_scalar_roundtrip':
            from datetime import datetime, timedelta, timezone
            from uuid import UUID

            stream = cls.create() if hasattr(cls, 'create') else cls.create_default()
            writer_cls = generated_type(pkg_name, 'DataWriter')
            reader_cls = generated_type(pkg_name, 'DataReader')
            writer = writer_cls.create_data_writer(stream.get_output_stream_at(0))

            guid = UUID('12345678-1234-5678-9abc-def012345678')
            timestamp = datetime(2024, 1, 2, 3, 4, 5, 6000, tzinfo=timezone.utc)
            duration = timedelta(days=1, seconds=2, microseconds=3000)
            text = 'dynwinrt'

            writer.write_byte(0xAB)
            writer.write_bytes(b'\x01\x02\x03')
            writer.write_boolean(True)
            writer.write_guid(guid)
            writer.write_int16(-1234)
            writer.write_int32(-12345678)
            writer.write_int64(-1234567890123)
            writer.write_uint16(54321)
            writer.write_uint32(3_000_000_000)
            writer.write_uint64(9_000_000_000_000_000_000)
            writer.write_single(1.25)
            writer.write_double(2.5)
            writer.write_date_time(timestamp)
            writer.write_time_span(duration)
            text_units = writer.measure_string(text)
            writer.write_string(text)
            pending = writer.unstored_buffer_length
            stored = await writer.store_async()
            flushed = await writer.flush_async()

            stream.seek(0)
            reader = reader_cls.create_data_reader(stream.get_input_stream_at(0))
            loaded = await reader.load_async(stored)
            values = {
                'byte': reader.read_byte(),
                'bytes': reader.read_bytes(bytearray(3)),
                'bool': reader.read_boolean(),
                'guid': reader.read_guid(),
                'i16': reader.read_int16(),
                'i32': reader.read_int32(),
                'i64': reader.read_int64(),
                'u16': reader.read_uint16(),
                'u32': reader.read_uint32(),
                'u64': reader.read_uint64(),
                'f32': reader.read_single(),
                'f64': reader.read_double(),
                'datetime': reader.read_date_time(),
                'duration': reader.read_time_span(),
                'text': reader.read_string(text_units),
            }
            remaining = reader.unconsumed_buffer_length
            writer_stream = writer.detach_stream()
            reader_stream = reader.detach_stream()
            writer.close()
            reader.close()

            expected = {
                'byte': 0xAB,
                'bytes': b'\x01\x02\x03',
                'bool': True,
                'guid': guid,
                'i16': -1234,
                'i32': -12345678,
                'i64': -1234567890123,
                'u16': 54321,
                'u32': 3_000_000_000,
                'u64': 9_000_000_000_000_000_000,
                'datetime': timestamp,
                'duration': duration,
                'text': text,
            }
            mismatches = {
                key: (expected[key], values[key])
                for key in expected
                if expected[key] != values[key]
            }
            if abs(values['f32'] - 1.25) > 0.0001:
                mismatches['f32'] = (1.25, values['f32'])
            if abs(values['f64'] - 2.5) > 1e-10:
                mismatches['f64'] = (2.5, values['f64'])
            if (
                pending <= 0
                or stored != pending
                or loaded != stored
                or not flushed
                or remaining != 0
                or writer_stream is None
                or reader_stream is None
                or mismatches
            ):
                cr['error'] = (
                    f'data stream roundtrip failed: pending={pending}, '
                    f'stored={stored}, loaded={loaded}, flushed={flushed}, '
                    f'remaining={remaining}, mismatches={mismatches!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'data_stream_constructor_roundtrip':
            writer_cls = generated_type(pkg_name, 'DataWriter')
            reader_cls = generated_type(pkg_name, 'DataReader')
            stream = cls()
            # The factories take IOutputStream/IInputStream; runtime-class streams
            # must dispatch through QueryInterface instead of raising TypeError.
            writer = writer_cls(stream)
            writer.write_int32(-7)
            writer.write_string('dynwinrt')
            stored = await writer.store_async()
            keyword_writer = writer_cls(output_stream=cls())
            keyword_writer.write_byte(1)
            keyword_stored = await keyword_writer.store_async()

            reader = reader_cls(stream.get_input_stream_at(0))
            loaded = await reader.load_async(stored)
            values = (reader.read_int32(), reader.read_string(8))
            stream.seek(0)
            runtime_class_reader = reader_cls(stream)
            runtime_class_loaded = await runtime_class_reader.load_async(stored)
            runtime_class_values = (
                runtime_class_reader.read_int32(),
                runtime_class_reader.read_string(8),
            )

            rejected = []
            for invalid in ((42,), ('stream',), (object(),)):
                try:
                    writer_cls(*invalid)
                    rejected.append(f'accepted {invalid!r}')
                except TypeError as error:
                    if 'No matching constructor for DataWriter' not in str(error):
                        rejected.append(f'unexpected error {error!r}')
            if (
                stored != 12
                or keyword_stored != 1
                or loaded != stored
                or runtime_class_loaded != stored
                or values != (-7, 'dynwinrt')
                or runtime_class_values != values
                or rejected
            ):
                cr['error'] = (
                    'runtime-class stream constructor dispatch failed: '
                    f'stored={stored}, keyword_stored={keyword_stored}, loaded={loaded}, '
                    f'runtime_class_loaded={runtime_class_loaded}, values={values!r}, '
                    f'runtime_class_values={runtime_class_values!r}, rejected={rejected!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'can_cast_non_object':
            runtime = importlib.import_module(f'{pkg_name}._runtime')
            iid = dw.WinGUID.parse('00000000-0000-0000-c000-000000000046')
            values = [
                dw.DynWinRTValue.null_value(),
                dw.DynWinRTValue.from_i32(1),
                dw.DynWinRTValue.from_hstring('not an object'),
                object(),
            ]
            results = [runtime._dynwinrt_can_cast(value, iid) for value in values]
            legacy = runtime._dynwinrt_legacy_call(
                lambda first, second: (first, second),
                ('first', 'second'),
                (1,),
                {'second': 2},
                'example',
            )
            legacy_error = None
            try:
                runtime._dynwinrt_legacy_call(
                    lambda value: value,
                    ('value',),
                    (),
                    {},
                    'example',
                )
            except TypeError as error:
                legacy_error = str(error)
            int_guards = [
                runtime._dynwinrt_legacy_int_guard('42'),
                runtime._dynwinrt_legacy_int_guard('not numeric'),
                runtime._dynwinrt_legacy_int_guard('42', 0, 100),
                runtime._dynwinrt_legacy_int_guard('42', 43, 100),
                runtime._dynwinrt_legacy_int_guard(float('inf')),
            ]
            int_error = None
            class UnexpectedIntError:
                def __int__(self):
                    raise RuntimeError('unexpected-int-error')
            try:
                runtime._dynwinrt_legacy_int_guard(UnexpectedIntError())
            except RuntimeError as error:
                int_error = str(error)
            released = dw.DynWinRTValue.from_i32(1)
            released.release()
            released_error = None
            try:
                runtime._dynwinrt_can_cast(released, iid)
            except RuntimeError as error:
                released_error = str(error)
            unsupported_iid = dw.WinGUID.parse(
                '11111111-1111-1111-1111-111111111111'
            )
            qi_subject = dw.DynWinRTValue.activation_factory(
                'Windows.Foundation.Uri'
            )
            unsupported_error = None
            try:
                unexpected_projection = qi_subject.cast(unsupported_iid)
            except OSError as error:
                unsupported_error = error.winerror
            else:
                unexpected_projection.release()
            unsupported = runtime._dynwinrt_can_cast(qi_subject, unsupported_iid)
            qi_subject.release()

            controlled_error = OSError(
                None,
                'controlled QI failure',
                None,
                -2147467259,
            )

            class FailingValue:
                def _try_query_interface(self, _iid):
                    raise controlled_error

            cast_module = sys.modules[runtime._dynwinrt_can_cast.__module__]
            original_value_type = cast_module.DynWinRTValue
            qi_error = None
            mismatch_error = None
            try:
                cast_module.DynWinRTValue = FailingValue
                runtime._dynwinrt_can_cast(FailingValue(), iid)
            except OSError as error:
                qi_error = error
            finally:
                cast_module.DynWinRTValue = original_value_type
            class MissingValue:
                pass
            try:
                cast_module.DynWinRTValue = MissingValue
                runtime._dynwinrt_can_cast(MissingValue(), iid)
            except RuntimeError as error:
                mismatch_error = str(error)
            finally:
                cast_module.DynWinRTValue = original_value_type
            if (
                results != [False, False, False, False]
                or legacy != (1, 2)
                or legacy_error != 'No matching overload for example'
                or int_guards != [True, False, True, False, False]
                or int_error != 'unexpected-int-error'
                or released_error is None
                or 'released' not in released_error
                or unsupported_error != -2147467262
                or unsupported
                or qi_error is not controlled_error
                or mismatch_error is None
                or 'regenerate all Python bindings' not in mismatch_error
            ):
                cr['error'] = (
                    'runtime dispatch helpers failed: '
                    f'casts={results!r}, legacy={legacy!r}, error={legacy_error!r}, '
                    f'int_guards={int_guards!r}, int_error={int_error!r}, '
                    f'released_error={released_error!r}, '
                    f'unsupported_error={unsupported_error!r}, '
                    f'unsupported={unsupported!r}, qi_error='
                    f'{getattr(qi_error, "winerror", None)!r}, '
                    f'mismatch_error={mismatch_error!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'calendar_comprehensive':
            obj.year = 2024
            obj.month = 1
            obj.day = 2
            obj.hour = 3
            obj.minute = 4
            obj.second = 5
            obj.nanosecond = 0
            numeric_properties = [
                'first_era',
                'last_era',
                'number_of_eras',
                'era',
                'first_year_in_this_era',
                'last_year_in_this_era',
                'number_of_years_in_this_era',
                'first_month_in_this_year',
                'last_month_in_this_year',
                'number_of_months_in_this_year',
                'first_day_in_this_month',
                'last_day_in_this_month',
                'number_of_days_in_this_month',
                'first_period_in_this_day',
                'last_period_in_this_day',
                'number_of_periods_in_this_day',
                'first_hour_in_this_period',
                'last_hour_in_this_period',
                'number_of_hours_in_this_period',
                'first_minute_in_this_hour',
                'last_minute_in_this_hour',
                'number_of_minutes_in_this_hour',
                'first_second_in_this_minute',
                'last_second_in_this_minute',
                'number_of_seconds_in_this_minute',
                'nanosecond',
            ]
            if not all(isinstance(getattr(obj, name), int) for name in numeric_properties):
                cr['error'] = 'Calendar numeric metadata returned a non-integer'
                return cr
            if not isinstance(obj.is_daylight_saving_time, bool):
                cr['error'] = 'Calendar daylight-saving property was not bool'
                return cr

            original = obj.get_date_time()
            clone = obj.clone()
            if clone is None or obj.compare(clone) != 0 or obj.compare_date_time(original) != 0:
                cr['error'] = 'Calendar clone or comparison failed'
                return cr

            for method, amount in [
                ('add_years', 1),
                ('add_months', 1),
                ('add_weeks', 1),
                ('add_days', 1),
                ('add_hours', 1),
                ('add_minutes', 1),
                ('add_seconds', 1),
                ('add_nanoseconds', 10_000),
            ]:
                before = obj.get_date_time()
                getattr(obj, method)(amount)
                if obj.get_date_time() == before:
                    cr['error'] = f'Calendar {method} did not change the value'
                    return cr
                getattr(obj, method)(-amount)
                if obj.get_date_time() != before:
                    cr['error'] = f'Calendar {method} did not round-trip'
                    return cr
            if obj.compare_date_time(original) != 0:
                cr['error'] = 'Calendar arithmetic changed the original value'
                return cr

            other = obj.clone()
            obj.add_days(1)
            obj.copy_to(other)
            if obj.compare(other) != 0:
                cr['error'] = 'Calendar copy_to did not copy the current value'
                return cr
            obj.set_date_time(original)

            calendar_system = obj.get_calendar_system()
            clock = obj.get_clock()
            time_zone = obj.get_time_zone()
            numeral_system = obj.numeral_system
            obj.change_calendar_system(calendar_system)
            obj.change_clock(clock)
            obj.change_time_zone(time_zone)
            obj.numeral_system = numeral_system
            constructed = [
                cls(),
                cls(['en-US']),
                cls(['en-US'], calendar_system, clock),
                cls(['en-US'], calendar_system, clock, time_zone),
            ]
            try:
                constructor_values = [
                    (
                        value.get_calendar_system(),
                        value.get_clock(),
                        value.get_time_zone(),
                    )
                    for value in constructed
                ]
            finally:
                for value in constructed:
                    dw.release_projected(value)
            if any(
                not all(isinstance(item, str) for item in values)
                for values in constructor_values
            ):
                cr['error'] = (
                    f'Calendar constructors returned invalid values: '
                    f'{constructor_values!r}'
                )
                return cr

            string_calls = [
                ('era_as_full_string', ()),
                ('era_as_string', ()),
                ('era_as_string', (3,)),
                ('year_as_string', ()),
                ('year_as_truncated_string', (2,)),
                ('year_as_padded_string', (4,)),
                ('month_as_full_string', ()),
                ('month_as_string', ()),
                ('month_as_string', (3,)),
                ('month_as_full_solo_string', ()),
                ('month_as_solo_string', ()),
                ('month_as_solo_string', (3,)),
                ('month_as_numeric_string', ()),
                ('month_as_padded_numeric_string', (2,)),
                ('day_as_string', ()),
                ('day_as_padded_string', (2,)),
                ('day_of_week_as_full_string', ()),
                ('day_of_week_as_string', ()),
                ('day_of_week_as_string', (3,)),
                ('day_of_week_as_full_solo_string', ()),
                ('day_of_week_as_solo_string', ()),
                ('day_of_week_as_solo_string', (3,)),
                ('period_as_full_string', ()),
                ('period_as_string', ()),
                ('period_as_string', (2,)),
                ('hour_as_string', ()),
                ('hour_as_padded_string', (2,)),
                ('minute_as_string', ()),
                ('minute_as_padded_string', (2,)),
                ('second_as_string', ()),
                ('second_as_padded_string', (2,)),
                ('nanosecond_as_string', ()),
                ('nanosecond_as_padded_string', (3,)),
                ('time_zone_as_full_string', ()),
                ('time_zone_as_string', ()),
                ('time_zone_as_string', (3,)),
            ]
            formatted = [
                getattr(obj, method)(*args)
                for method, args in string_calls
            ]
            if not all(isinstance(value, str) for value in formatted):
                cr['error'] = 'Calendar formatting returned a non-string'
                return cr

            minimum = obj.clone()
            maximum = obj.clone()
            minimum.set_to_min()
            maximum.set_to_max()
            if minimum.compare(maximum) >= 0:
                cr['error'] = 'Calendar min/max ordering was invalid'
                return cr
            obj.set_to_now()
            if not isinstance(obj.resolved_language, str):
                cr['error'] = 'Calendar resolved_language was not a string'
            else:
                cr['pass'] = True

        elif kind == 'storage_query_temp_folder':
            from pathlib import Path
            from tempfile import TemporaryDirectory

            with TemporaryDirectory(prefix='dynwinrt-query-') as temp_dir:
                root = Path(temp_dir)
                (root / 'alpha.txt').write_text('alpha', encoding='utf-8')
                (root / 'beta.txt').write_text('beta', encoding='utf-8')

                folder = await cls.get_folder_from_path_async(str(root))
                if folder is None or not Path(folder.path).samefile(root):
                    cr['error'] = (
                        'StorageFolder path lookup failed: '
                        f'expected={str(root)!r}, actual={getattr(folder, "path", None)!r}'
                    )
                    return cr

                direct_files = await (
                    folder.get_files_async_overload_default_options_start_and_count()
                )
                common_file_query = generated_type(pkg_name, 'CommonFileQuery').DefaultQuery
                common_folder_query = generated_type(pkg_name, 'CommonFolderQuery').DefaultQuery
                canonical_files = [
                    await folder.get_files_async(),
                    await folder.get_files_async(common_file_query),
                    await folder.get_files_async(common_file_query, 0, 10),
                ]
                canonical_folders = [
                    await folder.get_folders_async(),
                    await folder.get_folders_async(common_folder_query),
                    await folder.get_folders_async(common_folder_query, 0, 10),
                ]
                canonical_items = [
                    await folder.get_items_async(),
                    await folder.get_items_async(0, 10),
                ]
                query = folder.create_file_query_overload_default()
                if query is None:
                    cr['error'] = 'StorageFolder.create_file_query returned null'
                    return cr
                count = await query.get_item_count_async()
                query_files = await query.get_files_async_default_start_and_count()
                canonical_query_files = [
                    await query.get_files_async(),
                    await query.get_files_async(0, 10),
                ]
                options = query.get_current_query_options()
                canonical_queries = [
                    folder.create_file_query(),
                    folder.create_file_query(common_file_query),
                    folder.create_file_query(options),
                ]
                query_folder = query.folder
                missing = await folder.try_get_item_async('missing.file')
                alpha = await folder.get_file_async('alpha.txt')

                if options is not None:
                    query.apply_new_query_options(options)

                folder_interface = folder.as_interface(
                    generated_type(pkg_name, 'IStorageFolder')
                )
                item_interface = alpha.as_interface(
                    generated_type(pkg_name, 'IStorageItem')
                )
                creation = generated_type(
                    pkg_name, 'CreationCollisionOption'
                ).ReplaceExisting
                created_file = await folder_interface.create_file_async(
                    'interface-file.txt'
                )
                replaced_file = await folder_interface.create_file_async(
                    'interface-file.txt', creation
                )
                created_folder = await folder_interface.create_folder_async(
                    'interface-folder'
                )
                replaced_folder = await folder_interface.create_folder_async(
                    'interface-folder', creation
                )
                interface_results = [
                    await folder_interface.get_file_async('alpha.txt'),
                    await folder_interface.get_item_async('alpha.txt'),
                    await folder_interface.get_files_async(),
                    await folder_interface.get_folders_async(),
                    await folder_interface.get_items_async(),
                    item_interface.name,
                    item_interface.path,
                    item_interface.attributes,
                    item_interface.date_created,
                    item_interface.is_of_type(
                        generated_type(pkg_name, 'StorageItemTypes').File
                    ),
                    await item_interface.get_basic_properties_async(),
                ]
                await replaced_file.delete_async()
                await replaced_folder.delete_async()
                dw.release_projected(folder_interface)
                dw.release_projected(item_interface)

                direct_names = sorted(file.name for file in direct_files or [])
                query_names = sorted(file.name for file in query_files or [])
                canonical_file_names = [
                    sorted(file.name for file in files or [])
                    for files in canonical_files
                ]
                canonical_query_names = [
                    sorted(file.name for file in files or [])
                    for files in canonical_query_files
                ]
                if (
                    direct_names != ['alpha.txt', 'beta.txt']
                    or query_names != direct_names
                    or any(names != direct_names for names in canonical_file_names)
                    or any(names != direct_names for names in canonical_query_names)
                    or any(folders for folders in canonical_folders)
                    or any(
                        sorted(item.name for item in items or [])
                        != ['alpha.txt', 'beta.txt']
                        for items in canonical_items
                    )
                    or any(value is None for value in canonical_queries)
                    or any(value is None for value in interface_results)
                    or created_file is None
                    or created_folder is None
                    or count != 2
                    or query_folder is None
                    or not query_folder.is_equal(folder)
                    or missing is not None
                    or alpha is None
                    or alpha.name != 'alpha.txt'
                    or not alpha.is_of_type(
                        generated_type(pkg_name, 'StorageItemTypes').File
                    )
                ):
                    cr['error'] = (
                        f'Storage query failed: direct={direct_names!r}, '
                        f'query={query_names!r}, count={count}, '
                        f'canonical_files={canonical_file_names!r}, '
                        f'canonical_query={canonical_query_names!r}, '
                        f'missing={missing!r}, alpha={alpha!r}'
                    )
                else:
                    cr['pass'] = True

        elif kind == 'storage_file_copy_overloads':
            from pathlib import Path
            from tempfile import TemporaryDirectory

            folder_cls = generated_type(pkg_name, 'StorageFolder')
            collision = generated_type(pkg_name, 'NameCollisionOption')
            with TemporaryDirectory(prefix='dynwinrt-copy-') as temp_dir:
                root = Path(temp_dir)
                (root / 'source.txt').write_text('payload', encoding='utf-8')
                for name in ('move1.txt', 'move2.txt', 'move3.txt'):
                    (root / name).write_text('move payload', encoding='utf-8')
                for name in ('documented', 'legacy'):
                    (root / name).mkdir()
                source = await cls.get_file_from_path_async(str(root / 'source.txt'))
                opened = await source.open_async(0)
                legacy_opened = await source.open_with_options_async(0, 0)
                documented = await folder_cls.get_folder_from_path_async(
                    str(root / 'documented')
                )
                legacy = await folder_cls.get_folder_from_path_async(str(root / 'legacy'))

                # CopyAsync overloads share the documented name; the folder argument is a
                # runtime class passed to an IStorageFolder parameter.
                copies = [
                    await source.copy_async(documented),
                    await source.copy_async(documented, 'named.txt'),
                    await source.copy_async(
                        documented, 'named.txt', collision.ReplaceExisting
                    ),
                    await source.copy_async(
                        destination_folder=documented,
                        desired_new_name='keyword.txt',
                    ),
                ]
                # Former [Overload] names keep calling the same ABI overload,
                # including a plain int for the NameCollisionOption parameter.
                legacy_copies = [
                    await source.copy_overload_default_name_and_options(legacy),
                    await source.copy_overload_default_options(legacy, 'named.txt'),
                    await source.copy_overload(legacy, 'named.txt', collision.ReplaceExisting),
                    await source.copy_overload(legacy, 'named.txt', 1),
                ]
                move1 = await cls.get_file_from_path_async(str(root / 'move1.txt'))
                move2 = await cls.get_file_from_path_async(str(root / 'move2.txt'))
                move3 = await cls.get_file_from_path_async(str(root / 'move3.txt'))
                await move1.move_async(documented)
                await move2.move_async(documented, 'moved2.txt')
                await move3.move_async(
                    documented, 'moved3.txt', collision.ReplaceExisting
                )
                rejected = []
                for arguments in (('not a folder',), (documented, 42)):
                    try:
                        await source.copy_async(*arguments)
                        rejected.append(f'accepted {arguments!r}')
                    except TypeError as error:
                        if 'No matching overload for copy_async' not in str(error):
                            rejected.append(f'unexpected error {error!r}')

                names = [copy.name for copy in copies]
                legacy_names = [copy.name for copy in legacy_copies]
                contents = sorted(
                    path.name
                    for path in (root / 'documented').iterdir()
                    if path.read_text(encoding='utf-8') == 'payload'
                )
                moved = sorted(
                    path.name
                    for path in (root / 'documented').iterdir()
                    if path.read_text(encoding='utf-8') == 'move payload'
                )
                if (
                    names != ['source.txt', 'named.txt', 'named.txt', 'keyword.txt']
                    or legacy_names != ['source.txt', 'named.txt', 'named.txt', 'named.txt']
                    or contents != ['keyword.txt', 'named.txt', 'source.txt']
                    or moved != ['move1.txt', 'moved2.txt', 'moved3.txt']
                    or opened is None
                    or legacy_opened is None
                    or rejected
                ):
                    cr['error'] = (
                        f'StorageFile copy overloads failed: names={names!r}, '
                        f'legacy={legacy_names!r}, contents={contents!r}, '
                        f'moved={moved!r}, '
                        f'opened={opened!r}, legacy_opened={legacy_opened!r}, '
                        f'rejected={rejected!r}'
                    )
                else:
                    cr['pass'] = True
                if opened is not None:
                    opened.close()
                if legacy_opened is not None:
                    legacy_opened.close()

        elif kind == 'random_access_stream_copy_overloads':
            stream_cls = generated_type(pkg_name, 'InMemoryRandomAccessStream')
            writer_cls = generated_type(pkg_name, 'DataWriter')
            reader_cls = generated_type(pkg_name, 'DataReader')
            source = stream_cls()
            writer = writer_cls(source)
            writer.write_string('0123456789')
            await writer.store_async()
            writer.detach_stream()

            async def read_all(stream):
                stream.seek(0)
                reader = reader_cls(stream)
                loaded = await reader.load_async(stream.size)
                return reader.read_string(loaded)

            results = []
            for copy in (
                lambda destination: cls.copy_async(source, destination),
                lambda destination: cls.copy_async(source, destination, 4),
                lambda destination: cls.copy_size_async(source, destination, 4),
            ):
                source.seek(0)
                destination = stream_cls()
                copied = await copy(destination)
                results.append((copied, await read_all(destination)))
            random_access = source.as_interface(
                generated_type(pkg_name, 'IRandomAccessStream')
            )
            stream_views = [
                random_access.get_input_stream_at(0),
                random_access.get_output_stream_at(random_access.size),
                random_access.clone_stream(),
            ]
            stream_properties = (
                random_access.can_read,
                random_access.can_write,
                random_access.position,
                random_access.size,
            )
            random_access.seek(0)
            random_access.size = random_access.size
            for view in stream_views:
                dw.release_projected(view)
            dw.release_projected(random_access)
            if results != [(10, '0123456789'), (4, '0123'), (4, '0123')]:
                cr['error'] = f'RandomAccessStream copy overloads failed: {results!r}'
            elif (
                stream_properties[0] is not True
                or stream_properties[1] is not True
                or not all(isinstance(value, int) for value in stream_properties[2:])
            ):
                cr['error'] = (
                    f'IRandomAccessStream properties failed: {stream_properties!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'decimal_formatter_overloads':
            formatter = cls()
            localized = cls(['en-US'], 'US')
            beyond_double = 2**53 + 1
            beyond_int64 = 2**64 - 1
            pairs = {
                'int': (formatter.format(5), formatter.format_int(5)),
                'double': (formatter.format(2.5), formatter.format_double(2.5)),
                'int64 precision': (
                    formatter.format(beyond_double),
                    formatter.format_int(beyond_double),
                ),
                'uint64': (
                    formatter.format(beyond_int64),
                    formatter.format_u_int(beyond_int64),
                ),
            }
            property_values = {
                'languages': formatter.languages,
                'geographic_region': formatter.geographic_region,
                'integer_digits': formatter.integer_digits,
                'fraction_digits': formatter.fraction_digits,
                'is_grouped': formatter.is_grouped,
                'is_decimal_point_always_displayed': (
                    formatter.is_decimal_point_always_displayed
                ),
                'numeral_system': formatter.numeral_system,
                'resolved_language': formatter.resolved_language,
                'resolved_geographic_region': formatter.resolved_geographic_region,
                'significant_digits': formatter.significant_digits,
                'number_rounder': formatter.number_rounder,
                'is_zero_signed': formatter.is_zero_signed,
            }
            for name in (
                'integer_digits',
                'fraction_digits',
                'is_grouped',
                'is_decimal_point_always_displayed',
                'numeral_system',
                'significant_digits',
                'is_zero_signed',
            ):
                setattr(formatter, name, property_values[name])

            formatted_int = formatter.format_int(5)
            formatted_uint = formatter.format_u_int(5)
            formatted_double = formatter.format_double(2.5)
            parsed = (
                formatter.parse_int(formatted_int),
                formatter.parse_u_int(formatted_uint),
                formatter.parse_double(formatted_double),
            )

            formatter_module = importlib.import_module(
                namespace_module_name(
                    pkg_name, 'Windows.Globalization.NumberFormatting'
                )
            )
            interface_values = []
            options = formatter.as_interface(
                formatter_module.INumberFormatterOptions
            )
            formatter2 = formatter.as_interface(
                formatter_module.INumberFormatter2
            )
            parser = formatter.as_interface(formatter_module.INumberParser)
            significant = formatter.as_interface(
                formatter_module.ISignificantDigitsOption
            )
            rounder = formatter.as_interface(
                formatter_module.INumberRounderOption
            )
            signed = formatter.as_interface(
                formatter_module.ISignedZeroOption
            )
            projected_interfaces = [
                options,
                formatter2,
                parser,
                significant,
                rounder,
                signed,
            ]
            try:
                interface_values.extend(
                    [
                        options.languages,
                        options.geographic_region,
                        options.integer_digits,
                        options.fraction_digits,
                        options.is_grouped,
                        options.is_decimal_point_always_displayed,
                        options.numeral_system,
                        options.resolved_language,
                        options.resolved_geographic_region,
                        formatter2.format_int(5),
                        formatter2.format_u_int(5),
                        formatter2.format_double(2.5),
                        parser.parse_int(formatted_int),
                        parser.parse_u_int(formatted_uint),
                        parser.parse_double(formatted_double),
                        significant.significant_digits,
                        rounder.number_rounder,
                        signed.is_zero_signed,
                    ]
                )
                options.integer_digits = options.integer_digits
                options.fraction_digits = options.fraction_digits
                options.is_grouped = options.is_grouped
                options.is_decimal_point_always_displayed = (
                    options.is_decimal_point_always_displayed
                )
                options.numeral_system = options.numeral_system
                significant.significant_digits = significant.significant_digits
                signed.is_zero_signed = signed.is_zero_signed
                for projected in projected_interfaces:
                    same_interface = projected.as_interface(type(projected))
                    dw.release_projected(same_interface)
            finally:
                for projected in projected_interfaces:
                    dw.release_projected(projected)

            mismatches = {
                name: values for name, values in pairs.items() if values[0] != values[1]
            }
            if (
                mismatches
                or localized.resolved_language == ''
                or parsed[0] != 5
                or parsed[1] != 5
                or parsed[2] != 2.5
                or any(value is None for value in interface_values[:9])
                or formatter.format(beyond_double)
                == formatter.format_double(float(beyond_double))
            ):
                cr['error'] = (
                    'DecimalFormatter overloads/options failed: '
                    f'pairs={pairs!r}, parsed={parsed!r}, '
                    f'properties={property_values!r}, interfaces={interface_values!r}'
                )
            else:
                cr['pass'] = True

        elif kind == 'xml_document_load_overloads':
            settings = generated_type(pkg_name, 'XmlLoadSettings')()
            loaded = []
            for load in (
                lambda: obj.load_xml('<documented />'),
                lambda: obj.load_xml('<settings />', settings),
                lambda: obj.load_xml(xml='<keyword />', load_settings=settings),
                lambda: obj.load_xml_with_settings('<legacy />', settings),
            ):
                load()
                loaded.append(obj.document_element.tag_name)
            if loaded != ['documented', 'settings', 'keyword', 'legacy']:
                cr['error'] = f'XmlDocument.load_xml overloads failed: {loaded!r}'
            else:
                cr['pass'] = True

        elif kind == 'calendar_documented_overloads':
            results = {
                'month': (obj.month_as_string(), obj.month_as_full_string()),
                'abbreviated month': (
                    obj.month_as_string(3),
                    obj.month_as_string(ideal_length=3),
                ),
                'day of week': (
                    obj.day_of_week_as_string(),
                    obj.day_of_week_as_full_string(),
                ),
            }
            if any(
                left != right or not isinstance(left, str) or not left
                for left, right in results.values()
            ):
                cr['error'] = f'Calendar documented overloads failed: {results!r}'
            else:
                cr['pass'] = True

        elif kind == 'async_cancellation':
            import dynwinrt as dw

            foundation_namespace = importlib.import_module(
                namespace_module_name(pkg_name, 'Windows.Foundation')
            )
            async_info_type = foundation_namespace.IAsyncInfo
            async_status_type = foundation_namespace.AsyncStatus
            started = threading.Event()
            release = threading.Event()
            cancel_seen = threading.Event()
            worker_errors = []

            def work(action):
                started.set()
                info = None
                try:
                    info = async_info_type.from_value(action)
                    while not release.wait(0.01):
                        if info.status == async_status_type.Canceled:
                            cancel_seen.set()
                            break
                except BaseException as error:
                    worker_errors.append(error)
                finally:
                    if info is not None:
                        dw.release_projected(info)

            # Generated ThreadPool.run_async keeps the IAsyncAction argument
            # raw, so the work item can inspect IAsyncInfo without installing
            # another completion handler.
            operation = cls.run_async(work)
            loop = asyncio.get_running_loop()

            if not await loop.run_in_executor(None, started.wait, 2.0):
                release.set()
                cr['error'] = 'ThreadPool work item did not start'
                return cr

            try:
                operation.wait()
                release.set()
                cr['error'] = 'wait() was not rejected on a running asyncio loop'
                return cr
            except RuntimeError as error:
                if 'asyncio event loop' not in str(error):
                    release.set()
                    cr['error'] = f'unexpected asyncio wait() error: {error}'
                    return cr

            sta_errors = []

            def block_on_sta():
                dw.ro_initialize(0)
                try:
                    operation.wait()
                except RuntimeError as error:
                    sta_errors.append(str(error))
                finally:
                    dw.ro_uninitialize()

            sta_thread = threading.Thread(target=block_on_sta)
            sta_thread.start()
            await loop.run_in_executor(None, sta_thread.join, 2.0)
            if sta_thread.is_alive():
                release.set()
                cr['error'] = 'STA wait() did not return'
                return cr
            if not sta_errors or 'STA thread' not in sta_errors[0]:
                release.set()
                cr['error'] = f'wait() was not rejected on STA: {sta_errors!r}'
                return cr

            task = asyncio.ensure_future(operation)
            await asyncio.sleep(0)
            try:
                operation.wait()
                task.cancel()
                release.set()
                cr['error'] = 'wait() was not rejected after awaiting started'
                return cr
            except RuntimeError as error:
                if 'after awaiting has started' not in str(error):
                    task.cancel()
                    release.set()
                    cr['error'] = f'unexpected started wait() error: {error}'
                    return cr
            task.cancel()
            try:
                await task
                cr['error'] = 'cancelled asyncio task completed successfully'
                return cr
            except asyncio.CancelledError:
                pass

            observed = await loop.run_in_executor(None, cancel_seen.wait, 2.0)
            release.set()
            if worker_errors:
                cr['error'] = f'work item failed: {worker_errors[0]}'
            elif not observed:
                cr['error'] = 'IAsyncInfo.Cancel was not observed by the work item'
            else:
                cr['pass'] = True

        elif kind == 'unscoped_uri_apartment_exit':
            for mode in ('del', 'shutdown'):
                marker = f'unscoped-uri-{mode}'
                error = run_isolated_apartment_check(
                    generated_dir, pkg_name, _UNSCOPED_URI_APARTMENT, marker, mode,
                    check_teardown=mode != 'shutdown',
                )
                if error is not None:
                    cr['error'] = error
                    return cr
            cr['pass'] = True

        elif kind == 'apartment_owner_reinitialization':
            runner = os.path.join(
                os.path.dirname(__file__), 'py_apartment_owner_reinitialization.py'
            )
            scenarios = runpy.run_path(runner)['SCENARIOS']
            for mode in (dw.RO_INIT_SINGLETHREADED, dw.RO_INIT_MULTITHREADED):
                for scenario in scenarios:
                    child = subprocess.run(
                        [
                            sys.executable, '-I', runner, '--generated', generated_dir,
                            '--mode', str(mode), '--scenario', scenario,
                        ],
                        capture_output=True, text=True, timeout=45, check=False,
                    )
                    marker = f'PASS owner-reinitialization {scenario} apartment={mode}'
                    if child.returncode or marker not in child.stdout:
                        cr['error'] = (
                            f'{marker}: isolated Python exited '
                            f'{hex(child.returncode & 0xFFFFFFFF)}: '
                            f'{child.stdout} {child.stderr}'
                        )
                        return cr
            cr['pass'] = True

        elif kind == 'threadpool_async_apartment_owner':
            for mode, marker in (
                ('pending', 'pending-async-retry'),
                ('agile', 'agile-pending-work'),
            ):
                error = run_isolated_apartment_check(
                    generated_dir, pkg_name, _THREADPOOL_ASYNC_APARTMENT, marker, mode,
                    # The agile case intentionally lets native work outlive the
                    # apartment. Its final signal precedes the delegate's return.
                    check_teardown=mode != 'agile',
                )
                if error is not None:
                    cr['error'] = error
                    return cr
            cr['pass'] = True

        elif kind == 'nonagile_async_apartment_exit':
            error = run_isolated_apartment_check(
                generated_dir,
                pkg_name,
                _NONAGILE_ASYNC_APARTMENT,
                'nonagile-async-owner-thread',
            )
            if error is None:
                cr['pass'] = True
            else:
                cr['error'] = error

        elif kind == 'device_information_async_collection':
            devices = await getattr(cls, member)()
            if devices is None or not isinstance(devices.size, int):
                cr['error'] = (
                    'DeviceInformation.find_all_async() did not return '
                    'a collection with an integer size'
                )
            else:
                cr['pass'] = True

        elif kind == 'object_value_roundtrip':
            from datetime import datetime, timedelta, timezone
            from uuid import UUID

            property_value_iid = dw.WinGUID.parse('4bd682dd-7554-40e9-9a9b-82654ede7e62')
            generated_kinds = generated_type(pkg_name, 'PropertyType')
            mirrored = {member.name: member.value for member in dw.values.PropertyType}
            if mirrored != {member.name: member.value for member in generated_kinds}:
                cr['error'] = 'dynwinrt.values.PropertyType differs from the metadata enum'
                return cr

            def stored_type(raw):
                view = raw.cast(property_value_iid)
                try:
                    return view.call_0(6, dw.DynWinRTType.i32_type()).to_number()
                finally:
                    view.release()

            point = generated_type(pkg_name, 'Point')
            size = generated_type(pkg_name, 'Size')
            rect = generated_type(pkg_name, 'Rect')
            uri = generated_type(pkg_name, 'Uri').create_uri('https://example.com/boxed')
            moment = datetime(2024, 5, 6, 7, 8, 9, 123456, tzinfo=timezone.utc)
            if hasattr(dw.DynWinRTValue, 'to_struct_fields'):
                check_struct_identity(pkg_name, dw, moment)
            v = dw.values
            cases = [
                # (factory, argument, PropertyType, unboxed with preserve_type=True)
                ('create_uint8', 200, 'UInt8', v.UInt8(200)),
                ('create_int16', -3, 'Int16', v.Int16(-3)),
                ('create_uint16', 65535, 'UInt16', v.UInt16(65535)),
                ('create_int32', -7, 'Int32', -7),
                ('create_uint32', 2**32 - 1, 'UInt32', v.UInt32(2**32 - 1)),
                ('create_int64', -(2**63), 'Int64', v.Int64(-(2**63))),
                ('create_uint64', 2**64 - 1, 'UInt64', v.UInt64(2**64 - 1)),
                ('create_single', 0.5, 'Single', v.Single(0.5)),
                ('create_double', 0.1, 'Double', 0.1),
                ('create_char16', 'x', 'Char16', v.Char16('x')),
                ('create_boolean', True, 'Boolean', True),
                ('create_string', 'text', 'String', 'text'),
                ('create_guid', UUID(int=5), 'Guid', UUID(int=5)),
                ('create_date_time', moment, 'DateTime', moment),
                ('create_time_span', timedelta(seconds=-5), 'TimeSpan', timedelta(seconds=-5)),
                ('create_point', point(1.5, 2.5), 'Point', v.Point(1.5, 2.5)),
                ('create_size', size(3.0, 4.0), 'Size', v.Size(3.0, 4.0)),
                ('create_rect', rect(1.0, 2.0, 3.0, 4.0), 'Rect', v.Rect(1.0, 2.0, 3.0, 4.0)),
                ('create_uint8_array', b'\x01\x02', 'UInt8Array', b'\x01\x02'),
                ('create_int16_array', [1, -2], 'Int16Array', v.Int16Array([1, -2])),
                ('create_uint16_array', [1, 2], 'UInt16Array', v.UInt16Array([1, 2])),
                ('create_int32_array', [1, -2], 'Int32Array', v.Int32Array([1, -2])),
                ('create_uint32_array', [1, 2], 'UInt32Array', v.UInt32Array([1, 2])),
                ('create_int64_array', [1, -2], 'Int64Array', v.Int64Array([1, -2])),
                ('create_uint64_array', [1, 2], 'UInt64Array', v.UInt64Array([1, 2])),
                ('create_single_array', [0.5, 1.5], 'SingleArray', v.SingleArray([0.5, 1.5])),
                ('create_double_array', [0.1, 2.0], 'DoubleArray', v.DoubleArray([0.1, 2.0])),
                ('create_char16_array', ['a', 'b'], 'Char16Array', v.Char16Array(['a', 'b'])),
                ('create_boolean_array', [True, False], 'BooleanArray', v.BooleanArray([True, False])),
                ('create_string_array', ['a', ''], 'StringArray', v.StringArray(['a', ''])),
                (
                    'create_inspectable_array',
                    [dw.DynWinRTValue.null_value(), dw.to_winrt_object(v.UInt32(9))],
                    'InspectableArray',
                    v.InspectableArray([None, v.UInt32(9)]),
                ),
                ('create_guid_array', [UUID(int=1)], 'GuidArray', v.GuidArray([UUID(int=1)])),
                ('create_date_time_array', [moment], 'DateTimeArray', v.DateTimeArray([moment])),
                ('create_time_span_array', [timedelta(1)], 'TimeSpanArray', v.TimeSpanArray([timedelta(1)])),
                ('create_point_array', [point(1.0, 2.0)], 'PointArray', v.PointArray([v.Point(1.0, 2.0)])),
                ('create_size_array', [size(1.0, 2.0)], 'SizeArray', v.SizeArray([v.Size(1.0, 2.0)])),
                ('create_rect_array', [rect(1.0, 2.0, 3.0, 4.0)], 'RectArray', v.RectArray([v.Rect(1.0, 2.0, 3.0, 4.0)])),
            ]
            covered = {kind_name for _, _, kind_name, _ in cases}
            if len(covered) != 37:
                cr['error'] = f'the round-trip matrix covers {len(covered)} PropertyTypes, not 37'
                return cr
            for factory, argument, kind_name, expected in cases:
                boxed = getattr(cls, factory)(argument)
                expected_kind = generated_kinds[kind_name]
                exact = dw.unbox_object(boxed, preserve_type=True)
                reboxed = dw.to_winrt_object(exact)
                again = dw.unbox_object(reboxed, preserve_type=True)
                if (
                    stored_type(boxed) != expected_kind
                    or stored_type(reboxed) != expected_kind
                    or type(exact) is not type(expected)
                    or exact != expected
                    or type(again) is not type(expected)
                    or again != expected
                ):
                    cr['error'] = (
                        f'{factory}: expected {expected!r} as {kind_name}, read {exact!r}, '
                        f'then {again!r} as {stored_type(reboxed)}'
                    )
                    return cr
            if dw.unbox_object(uri._obj) is not uri._obj:
                cr['error'] = 'a non-IPropertyValue object lost its identity'
            else:
                cr['pass'] = True

        elif kind == 'object_value_storage_properties':
            from datetime import datetime, timezone
            from pathlib import Path
            from tempfile import TemporaryDirectory

            with TemporaryDirectory(prefix='dynwinrt-values-') as temp_dir:
                path = Path(temp_dir) / 'sample.txt'
                path.write_bytes(b'dynwinrt' * 3)
                modified_at = datetime.fromtimestamp(path.stat().st_mtime, timezone.utc)
                storage_file = await getattr(cls, member)(str(path))
                properties = await storage_file.properties.retrieve_properties_async(
                    ['System.Size', 'System.DateModified']
                )
                size = properties['System.Size']
                modified = dw.unbox_object(properties['System.DateModified'])
                exact_size = dw.unbox_object(size, preserve_type=True)
                reboxed = dw.to_winrt_object(exact_size)
                if type(dw.unbox_object(size)) is not int or dw.unbox_object(size) != 24:
                    cr['error'] = f'System.Size unboxed as {dw.unbox_object(size)!r}'
                elif type(exact_size) is not dw.values.UInt64 or exact_size != 24:
                    cr['error'] = f'System.Size preserved as {exact_size!r}'
                elif type(dw.unbox_object(reboxed, preserve_type=True)) is not dw.values.UInt64:
                    cr['error'] = 'System.Size did not re-box as UInt64'
                elif (
                    not isinstance(modified, datetime)
                    or modified.tzinfo is not timezone.utc
                    or abs((modified - modified_at).total_seconds()) > 5
                ):
                    cr['error'] = (
                        f'System.DateModified unboxed as {modified!r}, '
                        f'expected about {modified_at!r}'
                    )
                else:
                    cr['pass'] = True

        elif kind == 'object_value_device_properties':
            from uuid import UUID

            devices = await getattr(cls, member)()
            checked = {}
            for device in devices:
                properties = device.properties
                for key, expected_type in (
                    ('System.ItemNameDisplay', str),
                    ('System.Devices.InterfaceEnabled', bool),
                    ('System.Devices.ContainerId', UUID),
                ):
                    if key in checked or key not in properties:
                        continue
                    raw = properties[key]
                    value = dw.unbox_object(raw)
                    if value is None:
                        continue
                    if (
                        type(value) is not expected_type
                        or dw.unbox_object(raw, preserve_type=True) != value
                    ):
                        cr['error'] = f'{key} unboxed as {value!r}'
                        return cr
                    checked[key] = value
                if len(checked) == 3:
                    break
            if 'System.ItemNameDisplay' not in checked:
                print('  skipped DeviceInformation.properties string: no device exposes one')
            cr['pass'] = True

        elif kind == 'object_value_view_maps':
            from datetime import datetime, timedelta, timezone

            v = dw.values
            kinds = v.PropertyType
            property_value_iid = dw.WinGUID.parse('4bd682dd-7554-40e9-9a9b-82654ede7e62')

            def stored_type(raw):
                view = raw.cast(property_value_iid)
                try:
                    return view.call_0(6, dw.DynWinRTType.i32_type()).to_number()
                finally:
                    view.release()

            moment = datetime(2024, 5, 6, 7, 8, 9, 123456, tzinfo=timezone(timedelta(hours=2)))
            writes = [
                # (key, value, PropertyType, value read back)
                ('count', 5, kinds.Int32, 5),
                ('name', 'text', kinds.String, 'text'),
                ('when', moment, kinds.DateTime, moment),
                ('port', v.UInt32(8080), kinds.UInt32, 8080),
                ('sizes', v.UInt16Array([1, 2]), kinds.UInt16Array, [1, 2]),
            ]
            expected = {key: read for key, _, _, read in writes}
            expected['empty'] = None
            observable_type = generated_type(
                pkg_name, 'IObservableMap_String_Object'
            )
            args_type = generated_type(pkg_name, 'IMapChangedEventArgs_String')
            for mapping in (obj, generated_type(pkg_name, 'ValueSet')()):
                label = type(mapping).__name__
                view = v.object_value_view(mapping)
                if type(view) is not v.MutableObjectValueView or view.raw is not mapping:
                    cr['error'] = f'{label}: object_value_view returned {view!r}'
                    return cr
                for key, value, kind_, read in writes:
                    view[key] = value
                    stored = stored_type(mapping[key])
                    if stored != kind_ or view[key] != read:
                        cr['error'] = f'{label}: {value!r} was stored as {stored}'
                        return cr

                events = []

                def observe_value(sender, args):
                    if args.key in ('event-null', 'event-boxed'):
                        sender_view = v.object_value_view(sender)
                        events.append((
                            sender,
                            args,
                            sender_view,
                            sender[args.key],
                            sender_view[args.key],
                        ))

                unsubscribe = mapping.subscribe_map_changed(observe_value)
                try:
                    view['event-null'] = None
                    view['event-boxed'] = 6
                finally:
                    unsubscribe()
                if (
                    len(events) != 2
                    or any(
                        not isinstance(sender, observable_type)
                        or not isinstance(args, args_type)
                        or sender_view.raw is not sender
                        for sender, args, sender_view, _, _ in events
                    )
                    or events[0][1].key != 'event-null'
                    or events[0][3:] != (None, None)
                    or events[1][1].key != 'event-boxed'
                    or not isinstance(events[1][3], dw.DynWinRTValue)
                    or stored_type(events[1][3]) != kinds.Int32
                    or events[1][4] != 6
                ):
                    cr['error'] = (
                        f'{label}: MapChanged Object sender/view boundary was {events!r}'
                    )
                    return cr
                events[1][2]['event-written'] = v.UInt32(9)
                if (
                    stored_type(mapping['event-written']) != kinds.UInt32
                    or events[1][2]['event-written'] != 9
                    or view['event-written'] != 9
                ):
                    cr['error'] = f'{label}: callback sender view did not write through'
                    return cr
                for key in ('event-null', 'event-boxed', 'event-written'):
                    del view[key]

                view['empty'] = None
                if mapping['empty'] is not None or dict(view) != expected or view != expected:
                    cr['error'] = f'{label}: the view reads {dict(view)!r}'
                    return cr
                view.update({'extra': 1.5}, other=True)
                if (
                    view.setdefault('count', 9) != 5
                    or view.setdefault('small', v.Int16(3)) != 3
                    or stored_type(mapping['small']) != kinds.Int16
                    or view.pop('extra') != 1.5
                    or view.pop('extra', None) is not None
                ):
                    cr['error'] = f'{label}: update, setdefault or pop failed'
                    return cr
                del view['other']
                if 'other' in view or 'extra' in mapping or len(view) != len(expected) + 1:
                    cr['error'] = f'{label}: deletion did not reach the map'
                    return cr

                exact = v.object_value_view(mapping, preserve_type=True)
                box = mapping['port']
                if type(exact['port']) is not v.UInt32:
                    cr['error'] = f'{label}: preserve_type read {exact["port"]!r}'
                    return cr
                exact['port'] = exact['port']
                if (
                    stored_type(mapping['port']) != kinds.UInt32
                    or mapping['port'].identity_raw() == box.identity_raw()
                ):
                    cr['error'] = f'{label}: writing back did not create a UInt32 box'
                    return cr
                invalid = ((2**31, OverflowError), ([], TypeError), ([1, 'a'], TypeError))
                for bad, error_type in invalid:
                    try:
                        view['bad'] = bad
                    except error_type:
                        continue
                    cr['error'] = f'{label}: writing {bad!r} did not raise {error_type.__name__}'
                    return cr
                if 'bad' in view:
                    cr['error'] = f'{label}: a failed write changed the map'
                    return cr

            view = v.object_value_view(obj)
            uri_cls = generated_type(pkg_name, 'Uri')
            uri = uri_cls('https://example.com/view')
            view['uri'] = uri
            if not isinstance(view['uri'], uri_cls) or view['uri']._obj.identity_raw() != uri._obj.identity_raw():
                cr['error'] = 'a runtime object lost its Uri projection or COM identity'
                return cr
            read_only = v.object_value_view(obj.get_view())
            if type(read_only) is not v.ObjectValueView or read_only['count'] != 5:
                cr['error'] = f'the IMapView view read {dict(read_only)!r}'
                return cr

            try:
                v.object_value_view(generated_type(pkg_name, 'StringMap')())
                cr['error'] = 'a StringMap was accepted'
                return cr
            except TypeError as error:
                if 'not a WinRT map with Object values' not in str(error):
                    raise
            interface = obj.as_interface(generated_type(pkg_name, 'IPropertySet'))
            direct = v.object_value_view(interface)
            direct['through'] = 7
            if view['through'] != 7 or v.unbox_object(interface['through']) != 7:
                cr['error'] = 'IPropertySet mapping/object_value_view did not reach the map'
                return cr
            iterable_view = obj.as_interface(
                generated_type(pkg_name, 'IIterable_IKeyValuePair_String_Object')
            )
            try:
                v.object_value_view(iterable_view)
                cr['error'] = 'a non-mapping IIterable wrapper was accepted'
                return cr
            except TypeError as error:
                if 'as_interface(IMap_String_Object)' not in str(error):
                    raise
            through = v.object_value_view(
                interface.as_interface(generated_type(pkg_name, 'IMap_String_Object'))
            )
            through['through_map'] = 8
            if view['through_map'] != 8:
                cr['error'] = 'the IMap_String_Object projection did not reach the map'
                return cr

            expected_release = f'This WinRT object {_RELEASED_REASON}'
            for map_class in (cls, generated_type(pkg_name, 'ValueSet')):
                label = map_class.__name__
                released_map = map_class()
                released_view = v.object_value_view(released_map)
                released_view['count'] = 5
                released_view['empty'] = None
                native_read_only = released_map.get_view()
                read_only_view = v.object_value_view(native_read_only)
                if (
                    released_view['empty'] is not None
                    or released_map['empty'] is not None
                    or read_only_view['empty'] is not None
                ):
                    cr['error'] = f'{label}: a live WinRT null was not preserved'
                    return cr

                dw.release_projected(released_map)
                if read_only_view['count'] != 5:
                    cr['error'] = f'{label}: releasing the map invalidated its separate IMapView'
                    return cr
                operations = (
                    ('view creation', lambda: v.object_value_view(released_map)),
                    ('raw read', lambda: released_view.raw['empty']),
                    (
                        'raw write',
                        lambda: released_view.raw.__setitem__('raw', dw.to_winrt_object(6)),
                    ),
                    ('read', lambda: released_view['empty']),
                    ('write', lambda: released_view.__setitem__('new', 7)),
                    ('get', lambda: released_view.get('missing', 9)),
                    ('items', lambda: list(released_view.items())),
                    ('update', lambda: released_view.update(new=7)),
                    ('setdefault', lambda: released_view.setdefault('new', 7)),
                    ('pop', lambda: released_view.pop('missing', 9)),
                )
                for operation, action in operations:
                    try:
                        action()
                    except RuntimeError as error:
                        if str(error) == expected_release:
                            continue
                        cr['error'] = f'{label} {operation}: unexpected error {error!s}'
                        return cr
                    cr['error'] = f'{label} {operation}: a released map was accepted'
                    return cr

                dw.release_projected(native_read_only)
                for operation, action in (
                    ('IMapView creation', lambda: v.object_value_view(native_read_only)),
                    ('IMapView read', lambda: read_only_view['empty']),
                    ('IMapView values', lambda: list(read_only_view.values())),
                ):
                    try:
                        action()
                    except RuntimeError as error:
                        if str(error) == expected_release:
                            continue
                        cr['error'] = f'{label} {operation}: unexpected error {error!s}'
                        return cr
                    cr['error'] = f'{label} {operation}: a released map was accepted'
                    return cr
            cr['pass'] = True

        elif kind == 'object_value_view_storage_properties':
            from datetime import datetime
            from pathlib import Path
            from tempfile import TemporaryDirectory

            with TemporaryDirectory(prefix='dynwinrt-view-') as temp_dir:
                path = Path(temp_dir) / 'sample.txt'
                path.write_bytes(b'dynwinrt' * 3)
                storage_file = await getattr(cls, member)(str(path))
                properties = await storage_file.properties.retrieve_properties_async(
                    ['System.Size', 'System.DateModified']
                )
                view = dw.values.object_value_view(properties)
                exact = dw.values.object_value_view(properties, preserve_type=True)
                converted = dict(view)
                if (
                    type(view) is not dw.values.MutableObjectValueView
                    or view.raw is not properties
                    or set(converted) != {'System.Size', 'System.DateModified'}
                    or type(converted['System.Size']) is not int
                    or converted['System.Size'] != 24
                    or not isinstance(converted['System.DateModified'], datetime)
                ):
                    cr['error'] = f'the properties view read {converted!r}'
                elif type(exact['System.Size']) is not dw.values.UInt64:
                    cr['error'] = f'System.Size preserved as {exact["System.Size"]!r}'
                else:
                    exact['System.Size'] = exact['System.Size']
                    written = dw.unbox_object(properties['System.Size'], preserve_type=True)
                    if type(written) is not dw.values.UInt64 or written != 24:
                        cr['error'] = f'System.Size was written back as {written!r}'
                    else:
                        cr['pass'] = True

        elif kind == 'object_value_view_guid_map':
            from uuid import UUID

            view = dw.values.object_value_view(obj)
            key = UUID(int=7)
            view[key] = dw.values.UInt32(9)
            converted = dict(view)
            if (
                type(view) is not dw.values.MutableObjectValueView
                or view.raw is not obj
                or converted != {key: 9}
            ):
                cr['error'] = f'the Guid-keyed Object map view read {converted!r}'
            else:
                cr['pass'] = True

        elif kind == 'object_value_view_device_properties':
            devices = await getattr(cls, member)()
            checked = 0
            for device in devices:
                properties = device.properties
                view = dw.values.object_value_view(properties)
                if type(view) is not dw.values.ObjectValueView or view.raw is not properties:
                    cr['error'] = f'DeviceInformation.properties view is {view!r}'
                    return cr
                converted = dict(view)
                if set(converted) != set(properties) or len(view) != len(properties):
                    cr['error'] = 'the device properties view lost keys'
                    return cr
                name = converted.get('System.ItemNameDisplay')
                if name is not None and type(name) is not str:
                    cr['error'] = f'System.ItemNameDisplay read as {name!r}'
                    return cr
                checked += 1
                if checked == 20:
                    break
            if not checked:
                print('  skipped DeviceInformation.properties view: no devices')
            cr['pass'] = True

        elif kind == 'bitmap_encoder_async_create':
            stream_cls = generated_type(pkg_name, 'InMemoryRandomAccessStream')
            stream = (
                stream_cls.create()
                if hasattr(stream_cls, 'create')
                else stream_cls.create_default()
            )
            encoder_id = (
                cls.get_jpeg_encoder_id()
                if hasattr(cls, 'get_jpeg_encoder_id')
                else cls.jpeg_encoder_id
            )
            encoder = await getattr(cls, member)(encoder_id, stream)
            if encoder is None:
                cr['error'] = 'BitmapEncoder.create_async() returned null'
            else:
                cr['pass'] = True

        elif kind == 'pod_point_input':
            from datetime import datetime, timedelta, timezone

            from dynwinrt import release_projected

            point_type = generated_type(pkg_name, 'Point')
            ink_point_type = generated_type(pkg_name, 'InkPoint')
            matrix_type = generated_type(pkg_name, 'Matrix3x2')
            standalone_stroke3 = generated_type(pkg_name, 'IInkStroke3')
            standalone_builder3 = generated_type(pkg_name, 'IInkStrokeBuilder3')
            builder_impl = importlib.import_module(
                implementation_module_name(pkg_name, namespace, 'InkStrokeBuilder')
            )
            stroke_impl = importlib.import_module(
                implementation_module_name(pkg_name, namespace, 'InkStroke')
            )
            ink_point_impl = importlib.import_module(
                implementation_module_name(pkg_name, namespace, 'InkPoint')
            )

            points = [point_type(x=1.25, y=2.5), point_type(x=3.5, y=4.75)]
            identity = matrix_type(
                m11=1.0, m12=0.0, m21=0.0, m22=1.0, m31=0.0, m32=0.0
            )
            shifted = matrix_type(
                m11=1.0, m12=0.0, m21=0.0, m22=1.0, m31=2.0, m32=3.0
            )
            assert identity == matrix_type(m11=1.0, m22=1.0)
            assert identity != shifted
            assert 'Matrix3x2(' in repr(shifted)

            started = datetime(2026, 1, 2, 3, 4, 5, tzinfo=timezone.utc)
            duration = timedelta(milliseconds=250)
            owned = []
            try:
                builder_ctor = cls()
                owned.append(builder_ctor)
                stroke = obj.create_stroke(points)
                assert stroke is not None
                owned.append(stroke)
                view = stroke.get_ink_points()
                assert view is not None
                owned.append(view)
                output = list(view)
                owned.extend(output)
                assert [point.position for point in output] == points
                assert len(view) == 2
                first_pt = view[0]
                assert first_pt is not None
                owned.append(first_pt)
                assert first_pt.position == points[0]
                assert view.get_many(0, output) == output

                # InkStroke core properties, mutation, cloning, and rendering segments
                rect = stroke.bounding_rect
                assert rect.width >= 0.0 and rect.height >= 0.0
                assert stroke.selected is False
                stroke.selected = True
                assert stroke.selected is True
                stroke.selected = False
                assert isinstance(stroke.recognized, bool)
                assert stroke.point_transform == identity
                stroke.point_transform = shifted
                assert stroke.point_transform == shifted
                cloned = stroke.clone()
                assert cloned is not None
                owned.append(cloned)
                assert cloned.point_transform == shifted
                segments_view = stroke.get_rendering_segments()
                assert segments_view is not None
                owned.append(segments_view)
                segments = list(segments_view)
                owned.extend(segments)
                assert len(segments) >= 1
                seg0 = segments[0]
                assert seg0 is not None
                _ = (
                    seg0.position,
                    seg0.bezier_control_point1,
                    seg0.bezier_control_point2,
                    seg0.pressure,
                    seg0.tilt_x,
                    seg0.tilt_y,
                    seg0.twist,
                )

                # InkPoint constructors & properties (IInkPoint + IInkPoint2)
                ip0 = ink_point_type(points[0], 0.5)
                ip1 = ink_point_type(points[1], 0.75, 10.0, -5.0, 123456)
                owned.extend([ip0, ip1])
                assert ip0.position == points[0]
                assert abs(ip0.pressure - 0.5) < 1e-5
                assert ip1.position == points[1]
                assert abs(ip1.pressure - 0.75) < 1e-5
                assert abs(ip1.tilt_x - 10.0) < 1e-5
                assert abs(ip1.tilt_y - (-5.0)) < 1e-5
                assert ip1.timestamp == 123456
                ip1_v2 = ip1.as_interface(ink_point_impl.IInkPoint2)
                owned.append(ip1_v2)
                assert abs(ip1_v2.tilt_x - 10.0) < 1e-5
                assert abs(ip1_v2.tilt_y - (-5.0)) < 1e-5
                assert ip1_v2.timestamp == 123456
                ip1_v2_from = ink_point_impl.IInkPoint2.from_value(ip1._obj)
                owned.append(ip1_v2_from)
                assert ip1_v2_from.timestamp == 123456

                # CreateStrokeFromInkPoints (2-arg and 4-arg overloads + interface views)
                stroke2 = obj.create_stroke_from_ink_points([ip0, ip1], identity)
                assert stroke2 is not None
                owned.append(stroke2)
                stroke3 = obj.create_stroke_from_ink_points(
                    [ip0, ip1], identity, started, duration
                )
                assert stroke3 is not None
                owned.append(stroke3)
                assert stroke3.id >= 0
                assert stroke3.pointer_id >= 0
                assert stroke3.stroke_started_time == started
                assert stroke3.stroke_duration == duration
                stroke3.stroke_started_time = None
                assert stroke3.stroke_started_time is None
                stroke3.stroke_started_time = started
                assert stroke3.stroke_started_time == started
                stroke3.stroke_duration = None
                assert stroke3.stroke_duration is None
                stroke3.stroke_duration = duration
                assert stroke3.stroke_duration == duration

                # Embedded & standalone builder/stroke interface views
                b2 = obj.as_interface(builder_impl.IInkStrokeBuilder2)
                b3_emb = obj.as_interface(builder_impl.IInkStrokeBuilder3)
                b3_std = obj.as_interface(standalone_builder3)
                b3_std_from = standalone_builder3.from_value(obj._obj)
                owned.extend([b2, b3_emb, b3_std, b3_std_from])
                for candidate_stroke in (
                    b2.create_stroke_from_ink_points([ip0, ip1], identity),
                    b3_emb.create_stroke_from_ink_points(
                        [ip0, ip1], identity, started, duration
                    ),
                    b3_std.create_stroke_from_ink_points(
                        [ip0, ip1], identity, started, duration
                    ),
                ):
                    assert candidate_stroke is not None
                    owned.append(candidate_stroke)

                s2_view = stroke3.as_interface(stroke_impl.IInkStroke2)
                s3_emb = stroke3.as_interface(stroke_impl.IInkStroke3)
                s4_view = stroke3.as_interface(stroke_impl.IInkStroke4)
                s3_std = stroke3.as_interface(standalone_stroke3)
                s3_std_from = standalone_stroke3.from_value(stroke3._obj)
                owned.extend([s2_view, s3_emb, s4_view, s3_std, s3_std_from])
                s2_view.point_transform = shifted
                assert s2_view.point_transform == shifted
                s2_pts = s2_view.get_ink_points()
                assert s2_pts is not None
                owned.append(s2_pts)
                assert len(s2_pts) == 2
                assert s4_view.pointer_id == stroke3.pointer_id
                for s3 in (s3_emb, s3_std, s3_std_from):
                    assert s3.id == stroke3.id
                    assert s3.stroke_started_time == started
                    assert s3.stroke_duration == duration
                    s3.stroke_started_time = started
                    s3.stroke_duration = duration

                cr['pass'] = True
            finally:
                for value in reversed(owned):
                    release_projected(value)

        elif kind == 'pod_geoposition_input':
            from dynwinrt import release_projected

            position_type = generated_type(pkg_name, 'BasicGeoposition')
            geopoint = generated_type(pkg_name, 'Geopoint')
            pack = importlib.import_module(position_type.__module__).pack_basic_geoposition

            class Interrupted(int):
                def __float__(self):
                    raise failure

            for failure in (KeyboardInterrupt(), asyncio.CancelledError()):
                for convert in (pack, geopoint.create):
                    try:
                        convert(position_type(Interrupted(1), 2, 3))
                    except (KeyboardInterrupt, asyncio.CancelledError) as error:
                        assert error is failure
                    else:
                        raise AssertionError('struct field conversion swallowed an interrupt')

            positions = [
                position_type(latitude=10, longitude=20, altitude=30),
                position_type(latitude=11, longitude=21, altitude=40),
            ]
            assert positions[0] != positions[1]
            assert 'BasicGeoposition(' in repr(positions[0])
            box_type = generated_type(pkg_name, 'GeoboundingBox')
            altitude_type = generated_type(pkg_name, 'AltitudeReferenceSystem')
            shape_type = generated_type(pkg_name, 'GeoshapeType')
            reference = altitude_type.Ellipsoid
            factories = [
                cls.create,
                cls.create_with_altitude_reference,
                cls.create_with_altitude_reference_and_spatial_reference,
            ]
            box_factories = [
                box_type.create,
                box_type.create_with_altitude_reference,
                box_type.create_with_altitude_reference_and_spatial_reference,
            ]
            computations = [
                box_type.try_compute,
                box_type.try_compute_with_altitude_reference,
                box_type.try_compute_with_altitude_reference_and_spatial_reference,
            ]
            for factory, box_factory, compute, args in zip(
                factories, box_factories, computations, [(), (reference,), (reference, 4326)]
            ):
                owned = []
                try:
                    path = factory(positions, *args)
                    owned.append(path)
                    view = path.positions
                    assert view is not None
                    owned.append(view)
                    assert list(view) == positions
                    assert len(view) == 2
                    assert view[0] == positions[0]
                    assert view.get_many(1, positions) == positions[1:]
                    assert view.index_of(positions[1]) == (1, True)
                    constructed = cls(positions, *args)
                    owned.append(constructed)
                    constructed_view = constructed.positions
                    assert constructed_view is not None
                    owned.append(constructed_view)
                    assert list(constructed_view) == positions
                    expected_altitude = reference if args else altitude_type.Terrain
                    for candidate in (path, constructed):
                        assert candidate.geoshape_type == shape_type.Geopath
                        assert candidate.spatial_reference_id == 4326
                        assert candidate.altitude_reference_system == expected_altitude
                    bounds = compute(positions, *args)
                    assert bounds is not None
                    owned.append(bounds)
                    overloaded_bounds = box_type.try_compute(positions, *args)
                    assert overloaded_bounds is not None
                    owned.append(overloaded_bounds)
                    assert overloaded_bounds.northwest_corner == bounds.northwest_corner
                    assert bounds.northwest_corner == position_type(
                        latitude=11, longitude=20, altitude=40
                    )
                    assert bounds.southeast_corner == position_type(
                        latitude=10, longitude=21, altitude=30
                    )
                    assert bounds.min_altitude == 30
                    assert bounds.max_altitude == 40
                    rebuilt = box_type(
                        bounds.northwest_corner, bounds.southeast_corner, *args
                    )
                    owned.append(rebuilt)
                    rebuilt_factory = box_factory(
                        bounds.northwest_corner, bounds.southeast_corner, *args
                    )
                    owned.append(rebuilt_factory)
                    assert rebuilt.northwest_corner == bounds.northwest_corner
                    assert rebuilt.southeast_corner == bounds.southeast_corner
                    assert rebuilt.center == bounds.center
                    assert rebuilt_factory.center == bounds.center
                    for candidate in (bounds, rebuilt, rebuilt_factory):
                        assert candidate.geoshape_type == shape_type.GeoboundingBox
                        assert candidate.spatial_reference_id == 4326
                        assert candidate.altitude_reference_system == expected_altitude
                    assert compute([], *args) is None
                    assert box_type.try_compute([], *args) is None
                finally:
                    for value in reversed(owned):
                        release_projected(value)
            cr['pass'] = True

        elif kind == 'scalar_and_struct_collections':
            from dynwinrt import (
                DynWinRTMethodSig,
                DynWinRTStruct,
                DynWinRTType,
                DynWinRTValue,
                WinGUID,
            )

            geo_type = DynWinRTType.struct_type(
                'Windows.Devices.Geolocation.BasicGeoposition',
                [DynWinRTType.f64_type()] * 3,
            )
            pos = DynWinRTStruct.create(geo_type)
            pos.set_f64(0, 47.64)
            pos.set_f64(1, -122.13)
            pos.set_f64(2, 50.0)
            guid_val = DynWinRTValue.from_guid(
                WinGUID.parse('9e365e57-48b2-4160-956f-c7385120bbfc')
            )
            owned = []
            try:
                # Map<GUID, BasicGeoposition> + Vector<f64>
                m = DynWinRTValue.create_map(
                    [guid_val],
                    [pos.to_value()],
                    DynWinRTType.guid_type(),
                    geo_type,
                )
                owned.append(m)
                map_iid = DynWinRTType.parameterized(
                    WinGUID.parse('3c2925fe-8519-45c1-aa79-197b6718c1c1'),
                    [DynWinRTType.guid_type(), geo_type],
                ).iid()
                map_iface = DynWinRTType.register_interface(
                    f'E2E.GuidGeoMap.{map_iid}', map_iid
                ).add_method(
                    'Lookup',
                    DynWinRTMethodSig()
                    .add_in(DynWinRTType.guid_type())
                    .add_out(geo_type),
                )
                typed_map = m.cast(map_iid)
                owned.append(typed_map)
                looked = map_iface.method(6).invoke(typed_map, [guid_val])
                owned.append(looked)
                assert looked.as_struct().get_f64(0) == 47.64
                assert looked.as_struct().get_f64(2) == 50.0

                fv = DynWinRTValue.create_vector(
                    [DynWinRTValue.from_f64(-0.0), DynWinRTValue.from_f64(3.5)],
                    DynWinRTType.f64_type(),
                )
                owned.append(fv)
                vec_iid = DynWinRTType.parameterized(
                    WinGUID.parse('913337e9-11a1-4345-a3a2-4e7f956e222d'),
                    [DynWinRTType.f64_type()],
                ).iid()
                vec_iface = (
                    DynWinRTType.register_interface(f'E2E.F64Vec.{vec_iid}', vec_iid)
                    .add_method(
                        'GetAt',
                        DynWinRTMethodSig()
                        .add_in(DynWinRTType.u32_type())
                        .add_out(DynWinRTType.f64_type()),
                    )
                    .add_method('get_Size', DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
                    .add_method('GetView', DynWinRTMethodSig().add_out(DynWinRTType.object()))
                    .add_method(
                        'IndexOf',
                        DynWinRTMethodSig()
                        .add_in(DynWinRTType.f64_type())
                        .add_out(DynWinRTType.u32_type())
                        .add_out(DynWinRTType.bool_type()),
                    )
                )
                typed_vec = fv.cast(vec_iid)
                owned.append(typed_vec)
                idx_out, found_out = vec_iface.method(9).invoke_all(
                    typed_vec, [DynWinRTValue.from_f64(0.0)]
                )
                assert found_out.to_bool() is True
                assert idx_out.to_number() == 0
                assert (
                    vec_iface.method(6)
                    .invoke(typed_vec, [DynWinRTValue.from_u32(1)])
                    .to_f64()
                    == 3.5
                )

                # Non-POD struct collections: SortEntry (HSTRING + bool) & HttpProgress (nullable IReference<u64>)
                sort_type = DynWinRTType.struct_type(
                    'Windows.Storage.Search.SortEntry',
                    [DynWinRTType.hstring(), DynWinRTType.bool_type()],
                )
                se1 = DynWinRTStruct.create(sort_type)
                se1.set_hstring(0, 'System.ItemName')
                se1.set_u8(1, 1)
                se2 = DynWinRTStruct.create(sort_type)
                se2.set_hstring(0, 'System.ItemName')
                se2.set_u8(1, 1)
                sort_map = DynWinRTValue.create_map(
                    [se1.to_value()],
                    [DynWinRTValue.from_i32(77)],
                    sort_type,
                    DynWinRTType.i32_type(),
                )
                owned.append(sort_map)
                sort_map_iid = DynWinRTType.parameterized(
                    WinGUID.parse('3c2925fe-8519-45c1-aa79-197b6718c1c1'),
                    [sort_type, DynWinRTType.i32_type()],
                ).iid()
                sort_map_iface = DynWinRTType.register_interface(
                    f'E2E.SortMap.{sort_map_iid}', sort_map_iid
                ).add_method(
                    'Lookup',
                    DynWinRTMethodSig()
                    .add_in(sort_type)
                    .add_out(DynWinRTType.i32_type()),
                )
                typed_sort_map = sort_map.cast(sort_map_iid)
                owned.append(typed_sort_map)
                assert (
                    sort_map_iface.method(6)
                    .invoke(typed_sort_map, [se2.to_value()])
                    .to_number()
                    == 77
                )
                cr['pass'] = True
            finally:
                for value in reversed(owned):
                    value.release()

        elif kind == 'nested_struct_runtime':
            from typing import get_type_hints

            namespace_module = importlib.import_module(
                namespace_module_name(pkg_name, namespace)
            )
            descriptor_type = getattr(namespace_module, 'Direct3DSurfaceDescription')
            nested_type = getattr(namespace_module, 'Direct3DMultisampleDescription')
            module = importlib.import_module(descriptor_type.__module__)
            pixel_format = generated_type(pkg_name, 'DirectXPixelFormat')
            pack = getattr(module, 'pack_direct3_d_surface_description')
            unpack = getattr(module, 'unpack_direct3_d_surface_description')
            constructor_hints = get_type_hints(
                descriptor_type.__init__,
                globalns={
                    **vars(module),
                    'DirectXPixelFormat': pixel_format,
                    'Direct3DMultisampleDescription': nested_type,
                },
            )
            if (
                constructor_hints.get('multisample_description')
                != nested_type | None
            ):
                cr['error'] = (
                    'nested struct constructor annotation did not resolve: '
                    f'{constructor_hints!r}'
                )
                return cr

            first = descriptor_type()
            second = descriptor_type()
            if (
                not isinstance(first.multisample_description, nested_type)
                or first.multisample_description is second.multisample_description
                or not isinstance(first.format, pixel_format)
            ):
                cr['error'] = 'nested struct defaults were not Python-native'
                return cr

            first.multisample_description.count = 4
            first.multisample_description.quality = 7
            first.format = pixel_format.R32G32B32A32Typeless
            roundtrip = unpack(pack(first).to_value())
            if (
                roundtrip.multisample_description.count != 4
                or roundtrip.multisample_description.quality != 7
                or roundtrip.format != pixel_format.R32G32B32A32Typeless
            ):
                cr['error'] = 'nested struct or enum did not round-trip'
            else:
                cr['pass'] = True

        elif kind == 'generated_helper_matrix':
            from pathlib import Path

            import dynwinrt as dw

            # This spec runs last. Earlier E2E specs validate real generated
            # call sites; this matrix covers the shared runtime once and each
            # module-local helper shape that remains after runtime extraction.
            property_type = generated_type(pkg_name, 'PropertyType')
            property_type_module = implementation_module_name(
                pkg_name, 'Windows.Foundation', 'PropertyType'
            )
            valid_enum = next(iter(property_type))
            invalid_enum = 2_000_000_000
            uri_type = generated_type(pkg_name, 'Uri')
            uri = uri_type(
                'https://example.com:8443/'
                'path/file.txt?name=value#fragment'
            )
            uri_module = implementation_module_name(
                pkg_name, 'Windows.Foundation', 'Uri'
            )
            delegate_name = (
                'TypedEventHandler_IMemoryBufferReference_Object'
            )
            delegate_module = importlib.import_module(
                namespace_module_name(pkg_name, 'Windows.Foundation')
            )
            delegate_iid = getattr(
                delegate_module,
                f'IID_{delegate_name}',
            )
            delegate_params = getattr(
                delegate_module,
                f'{delegate_name}_PARAM_TYPES',
            )
            reference_type = generated_type(pkg_name, 'IReference_UInt32')
            value_type = dw.DynWinRTType.u32_type()
            runtime_module = importlib.import_module(f'{pkg_name}._runtime')
            module_paths = [
                path
                for path in sorted((Path(generated_dir) / 'src' / pkg_name).glob('*.py'))
                if path.name not in ('__init__.py', '_runtime.py')
            ]
            shared_definitions = (
                'def _dynwinrt_enum(',
                'def _dynwinrt_delegate(',
                'def _dynwinrt_delegate_create(',
                'def _dynwinrt_delegate_from_value(',
                'def _dynwinrt_delegate_from_native(',
                'def _dynwinrt_wrap_delegates(',
                'def _dynwinrt_wrap_values(',
                'def _dynwinrt_box_reference(',
                'def _dynwinrt_unbox_reference(',
            )
            for module_path in module_paths:
                source = module_path.read_text(encoding='utf-8')
                if any(definition in source for definition in shared_definitions):
                    cr['error'] = (
                        f'{module_path.name}: shared runtime helper was duplicated'
                    )
                    return cr

            counters = {
                'modules': len(module_paths),
                'enum': 0,
                'delegate': 0,
                'wrap_values': 0,
                'ireference': 0,
                'struct_helpers': 0,
                'projection': 0,
            }

            uri_impl = importlib.import_module(uri_module)
            projected_uri = dw.project_as(uri._obj, uri_type)
            can_cast = runtime_module._dynwinrt_can_cast
            uri_iid = getattr(uri_impl, 'IID_IUriRuntimeClass')
            unsupported_iid = dw.WinGUID.parse(
                '11111111-1111-1111-1111-111111111111'
            )
            if (
                not can_cast(uri, uri_iid)
                or can_cast(object(), uri_iid)
                or can_cast(uri, unsupported_iid)
            ):
                cr['error'] = 'RuntimeClass overload QI guard failed'
                return cr
            query = uri.query_parsed
            if query is None:
                cr['error'] = 'Uri query projection returned None'
                return cr
            decoder_impl = importlib.import_module(
                implementation_module_name(
                    pkg_name,
                    'Windows.Foundation',
                    'WwwFormUrlDecoder',
                )
            )
            entry = query[0]
            entry_index = query.index_of(entry)
            entries = query.get_many(0, [entry])
            iterator = query.first()
            iterated_entry = next(iterator) if iterator is not None else None
            view = query.as_interface(
                getattr(
                    decoder_impl,
                    'IVectorView_IWwwFormUrlDecoderEntry',
                )
            )
            view_entry = view.get_at(0)
            view_index = view.index_of(entry)
            view_entries = view.get_many(0, [entry])
            iterable = query.as_interface(
                getattr(
                    decoder_impl,
                    'IIterable_IWwwFormUrlDecoderEntry',
                )
            )
            iterable_iterator = iterable.first()
            iterable_entry = (
                next(iterable_iterator)
                if iterable_iterator is not None
                else None
            )
            combined = uri.combine_uri('child.txt')
            canonical_type = getattr(
                uri_impl,
                'IUriRuntimeClassWithAbsoluteCanonicalUri',
            )
            try:
                dw.project_as(uri._obj, canonical_type)
                cr['error'] = 'project_as accepted an embedded interface'
                return cr
            except TypeError:
                pass
            canonical = canonical_type.from_value(uri._obj)
            stringable = uri.as_interface(getattr(uri_impl, 'IStringable'))
            uri_strings = (
                uri.absolute_uri,
                uri.display_uri,
                uri.domain,
                uri.extension,
                uri.fragment,
                uri.host,
                uri.password,
                uri.path,
                uri.query,
                uri.raw_uri,
                uri.scheme_name,
                uri.user_name,
                uri.absolute_canonical_uri,
                uri.display_iri,
                uri.to_string(),
                str(uri),
                repr(uri),
                canonical.absolute_canonical_uri,
                canonical.display_iri,
                stringable.to_string(),
            )
            if (
                projected_uri is not uri
                or len(query) != 1
                or query.get_first_value_by_name('name') != 'value'
                or entry.name != 'name'
                or entry.value != 'value'
                or entry_index != (0, True)
                or len(entries) != 1
                or iterated_entry is None
                or iterated_entry.value != 'value'
                or view.size != 1
                or view_entry is None
                or view_entry.name != 'name'
                or view_index != (0, True)
                or len(view_entries) != 1
                or iterable_entry is None
                or iterable_entry.value != 'value'
                or combined is None
                or not combined.path.endswith('/path/child.txt')
                or not uri.equals(uri)
                or uri.port != 8443
                or uri.suspicious
                or not all(isinstance(value, str) for value in uri_strings)
            ):
                cr['error'] = 'generated projection helper matrix failed'
                return cr
            # Verify sealed exact-IID wrapping preserves ProjectedLifetimeScope wrapper
            # identity (a is b) and releases redundant native handles for both plain
            # sealed classes (Uri) and sealed collection classes (WwwFormUrlDecoder).
            dup_uri_native = uri._obj.cast(type(uri)._dynwinrt_default_iid)
            uri_exact_again = type(uri)._from_native_exact(dup_uri_native)
            if uri_exact_again is not uri or not dup_uri_native.is_released():
                cr['error'] = (
                    'Uri._from_native_exact did not preserve wrapper identity or '
                    'release redundant native handle'
                )
                return cr
            dup_query_native = query._obj.cast(type(query)._dynwinrt_default_iid)
            query_exact_again = type(query)._from_native_exact(dup_query_native)
            if query_exact_again is not query or not dup_query_native.is_released():
                cr['error'] = (
                    'WwwFormUrlDecoder._from_native_exact did not preserve wrapper '
                    'identity or release redundant native handle'
                )
                return cr
            counters['projection'] = 1

            enum_helper = runtime_module._dynwinrt_enum
            converted = enum_helper(
                property_type_module.removeprefix(f'{pkg_name}.'),
                'PropertyType',
                int(valid_enum),
            )
            unknown = enum_helper(
                property_type_module.removeprefix(f'{pkg_name}.'),
                'PropertyType',
                invalid_enum,
            )
            if not isinstance(converted, property_type):
                cr['error'] = 'shared runtime did not project a valid enum'
                return cr
            if type(unknown) is not int or unknown != invalid_enum:
                cr['error'] = 'shared runtime did not preserve an unknown enum'
                return cr
            counters['enum'] = 1

            delegate_helper = runtime_module._dynwinrt_delegate
            raw = dw.DynWinRTValue.null_value()
            if delegate_helper(raw, delegate_iid, delegate_params) is not raw:
                cr['error'] = 'shared runtime did not preserve a raw delegate'
                return cr
            try:
                delegate_helper(17, delegate_iid, delegate_params)
                cr['error'] = 'shared runtime accepted an invalid delegate'
                return cr
            except TypeError:
                pass
            try:
                delegate_helper(lambda *_args: None, None, None)
                cr['error'] = 'shared runtime accepted incomplete event delegate metadata'
                return cr
            except TypeError:
                pass
            callback_value = delegate_helper(
                lambda *_args: None,
                delegate_iid,
                delegate_params,
            )
            if not isinstance(callback_value, dw.DynWinRTValue):
                cr['error'] = 'shared runtime did not wrap a callable delegate'
                return cr
            callback_value.release()
            create_delegate = getattr(delegate_module, f'{delegate_name}Create')
            wrap_delegate = getattr(delegate_module, f'{delegate_name}FromValue')
            invoked = []
            created_delegate = create_delegate(lambda s, a: invoked.append((s, a)))
            callable_delegate = wrap_delegate(created_delegate)
            if callable_delegate is None or wrap_delegate(raw) is not None:
                cr['error'] = 'generated delegate Create/FromValue helper failed'
                return cr
            callable_delegate(None, None)
            if invoked != [(None, None)]:
                cr['error'] = f'generated delegate FromValue call failed: {invoked!r}'
                return cr
            callable_delegate._obj.release()
            created_delegate.release()

            delegate_rel_module = delegate_module.__name__.removeprefix(f'{pkg_name}.')
            from_native_name = f'{delegate_name}FromValue'
            from_native_helper = runtime_module._dynwinrt_delegate_from_native
            wrap_delegates_helper = runtime_module._dynwinrt_wrap_delegates
            if from_native_helper(delegate_rel_module, from_native_name, raw) is not None:
                cr['error'] = '_dynwinrt_delegate_from_native did not return None for null'
                return cr
            released_delegate = dw.DynWinRTValue.null_value()
            released_delegate.release()
            try:
                from_native_helper(delegate_rel_module, from_native_name, released_delegate)
                cr['error'] = '_dynwinrt_delegate_from_native accepted a released value'
                return cr
            except RuntimeError:
                pass
            owned_raw = create_delegate(lambda s, a: invoked.append(('owned', s, a)))
            owned_callable = from_native_helper(
                delegate_rel_module, from_native_name, owned_raw
            )
            if owned_callable is None or not owned_raw.is_released():
                cr['error'] = '_dynwinrt_delegate_from_native did not transfer ownership'
                return cr
            owned_callable(None, None)
            dw.release_projected(owned_callable)

            batch_raw_live = create_delegate(lambda s, a: invoked.append(('batch', s, a)))
            batch_wrapped = wrap_delegates_helper(
                delegate_rel_module,
                from_native_name,
                [dw.DynWinRTValue.null_value(), batch_raw_live],
            )
            if (
                len(batch_wrapped) != 2
                or batch_wrapped[0] is not None
                or batch_wrapped[1] is None
                or not batch_raw_live.is_released()
            ):
                cr['error'] = '_dynwinrt_wrap_delegates failed without limit'
                return cr
            batch_wrapped[1](None, None)
            dw.release_projected(batch_wrapped[1])

            lim_first = create_delegate(lambda s, a: invoked.append(('limit', s, a)))
            lim_trailing = create_delegate(lambda s, a: invoked.append(('dropped', s, a)))
            lim_wrapped = wrap_delegates_helper(
                delegate_rel_module,
                from_native_name,
                [lim_first, lim_trailing],
                1,
            )
            if (
                len(lim_wrapped) != 1
                or lim_wrapped[0] is None
                or not lim_first.is_released()
                or not lim_trailing.is_released()
            ):
                cr['error'] = '_dynwinrt_wrap_delegates failed with limit'
                return cr
            dw.release_projected(lim_wrapped[0])

            rb_first = create_delegate(lambda s, a: None)
            rb_third = create_delegate(lambda s, a: None)

            class _BoomRollbackValue:
                def __init__(self, inner, *, boom_self=False, boom_projected=False):
                    self._inner = inner
                    self._boom_self = boom_self
                    self._boom_projected = boom_projected
                    self.called = False

                def is_released(self):
                    return False

                def is_null(self):
                    return False

                def cast(self, iid):
                    native = self._inner.cast(iid)
                    if not self._boom_projected:
                        return native

                    class _BoomNative:
                        def __init__(self_inner):
                            self_inner._boomed = False

                        def is_released(self_inner):
                            return native.is_released()

                        def release(self_inner):
                            if not self_inner._boomed:
                                self_inner._boomed = True
                                native.release()
                                raise RuntimeError('projected cleanup boom')

                    return _BoomNative()

                def release(self):
                    self.called = True
                    self._inner.release()
                    if self._boom_self:
                        raise RuntimeError('remaining cleanup boom')

            rb_boom_first = _BoomRollbackValue(
                create_delegate(lambda s, a: None), boom_projected=True
            )
            rb_boom_rem = _BoomRollbackValue(
                create_delegate(lambda s, a: None), boom_self=True
            )
            try:
                wrap_delegates_helper(
                    delegate_rel_module,
                    from_native_name,
                    [rb_first, rb_boom_first, released_delegate, rb_boom_rem, rb_third],
                )
                cr['error'] = '_dynwinrt_wrap_delegates accepted a released element'
                return cr
            except RuntimeError as error:
                if 'released' not in str(error):
                    cr['error'] = f'rollback masked original error: {error}'
                    return cr
            if not rb_first.is_released() or not rb_third.is_released() or not rb_boom_rem.called:
                cr['error'] = '_dynwinrt_wrap_delegates did not roll back remaining elements'
                return cr
            counters['delegate'] = 1

            wrapped = runtime_module._dynwinrt_wrap_values(
                uri_module.removeprefix(f'{pkg_name}.'),
                'Uri',
                [dw.DynWinRTValue.null_value(), uri._obj],
            )
            if wrapped[0] is not None or not isinstance(wrapped[1], uri_type):
                cr['error'] = 'shared runtime value wrapping branches failed'
                return cr
            if wrapped[1] is not uri:
                cr['error'] = 'shared runtime did not reuse wrapper identity'
                return cr
            counters['wrap_values'] = 1

            for namespace, struct_name, values in (
                (
                    'Windows.Data.Text',
                    'TextSegment',
                    {'start_position': 3, 'length': 5},
                ),
                (
                    'Windows.Foundation',
                    'EventRegistrationToken',
                    {'value': 9},
                ),
            ):
                struct_module = importlib.import_module(
                    f'{namespace_module_name(pkg_name, namespace)}.'
                    f'{to_snake_case(struct_name)}'
                )
                struct_type = getattr(struct_module, struct_name)
                pack = getattr(
                    struct_module,
                    f'pack_{to_snake_case(struct_name)}',
                )
                unpack = getattr(
                    struct_module,
                    f'unpack_{to_snake_case(struct_name)}',
                )
                value = struct_type(**values)
                roundtrip = unpack(pack(value).to_value())
                if roundtrip != value or struct_name not in repr(roundtrip):
                    cr['error'] = (
                        f'{struct_name}: canonical struct helper roundtrip failed'
                    )
                    return cr
                if roundtrip.__eq__(object()) is not NotImplemented:
                    cr['error'] = (
                        f'{struct_name}: struct equality accepted another type'
                    )
                    return cr
                counters['struct_helpers'] += 1

            box_reference = getattr(runtime_module, '_dynwinrt_box_reference', None)
            unbox_reference = getattr(runtime_module, '_dynwinrt_unbox_reference', None)
            if box_reference is not None and unbox_reference is not None:
                raw = dw.DynWinRTValue.null_value()
                if (
                    box_reference(
                        raw,
                        value_type,
                        dw.DynWinRTValue.from_u32,
                    )
                    is not raw
                ):
                    cr['error'] = '_runtime: raw IReference was not preserved'
                    return cr
                if not box_reference(
                    None,
                    value_type,
                    dw.DynWinRTValue.from_u32,
                ).is_null():
                    cr['error'] = '_runtime: None IReference was not null'
                    return cr
                boxed = box_reference(
                    17,
                    value_type,
                    dw.DynWinRTValue.from_u32,
                )
                reference = reference_type.from_value(boxed)
                if unbox_reference(reference) != 17:
                    cr['error'] = '_runtime: IReference did not unbox'
                    return cr
                if unbox_reference(23) != 23:
                    cr['error'] = '_runtime: native optional value changed'
                    return cr
                counters['ireference'] += 1

            uri._obj.release()
            if (
                counters['modules'] < 100
                or counters['enum'] != 1
                or counters['delegate'] != 1
                or counters['wrap_values'] != 1
                or counters['ireference'] < 1
                or counters['struct_helpers'] != 2
                or counters['projection'] != 1
            ):
                cr['error'] = f'generated helper matrix was too small: {counters}'
            else:
                print(f'  generated helper matrix: {counters}')
                cr['pass'] = True

        else:
            cr['error'] = f'unknown check kind: {kind}'

    except Exception as e:
        cr['error'] = str(e)

    return cr


def main():
    parser = argparse.ArgumentParser(description='E2E Python test runner')
    parser.add_argument('--specs', required=True, help='Path to e2e_specs.json')
    parser.add_argument('--generated', required=True, help='Path to generated Python package dir')
    parser.add_argument('--output', default=None, help='Path to write results.json')
    args = parser.parse_args()

    # This source-only harness deliberately avoids installing generated projects.
    gen_parent = os.path.join(os.path.abspath(args.generated), "src")
    with open(os.path.join(args.generated, ".dynwinrt-generator.json"), encoding="utf-8") as stamp:
        gen_pkg = json.load(stamp)["layout"]["import_name"]
    sys.path.insert(0, gen_parent)

    import dynwinrt as dw

    # Load specs
    with open(args.specs) as f:
        data = json.load(f)

    specs = [s for s in data['specs'] if 'py' in s.get('langs', ['py', 'ts']) and not s.get('skip_reason')]

    results = []

    async def run_all_specs():
        for spec in specs:
            results.append(await run_spec(spec, args.generated, gen_pkg))

    try:
        with watch_diagnostics("winrt", dw.get_runtime_diagnostics), dw.RoApartment(1):
            asyncio.run(run_all_specs())
    finally:
        failed = report_results(results, args.output)
    sys.exit(1 if failed else 0)


def report_results(results, output_path):
    passed = 0
    failed = 0
    for r in results:
        if r['pass']:
            passed += 1
            print(f"  PASS {r['id']}")
        else:
            failed += 1
            err = r['error'] or '; '.join(c['error'] for c in r['checks'] if not c['pass'])
            print(f"  FAIL {r['id']}: {err}")

    print(f"\n  Python: {passed} passed, {failed} failed")

    # Write results
    output = {
        'language': 'py',
        'total': len(results),
        'passed': passed,
        'failed': failed,
        'results': results,
    }

    if output_path:
        with open(output_path, 'w') as f:
            json.dump(output, f, indent=2)

    return failed


if __name__ == '__main__':
    main()
