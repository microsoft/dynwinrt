# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Tick-exact 100ns arithmetic, total_seconds(), typing, and cold-import tests for WinRTTimeSpan."""

from datetime import timedelta
import importlib.util
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import textwrap

import pytest

import dynwinrt
from dynwinrt import WinRTTimeSpan


class _IntSub(int):
    pass


class _FloatSub(float):
    pass


def test_timespan_multiplication_tick_exact():
    t1 = WinRTTimeSpan(1)

    res = t1 * 10
    assert type(res) is timedelta
    assert res == timedelta(microseconds=1)

    rres = 10 * t1
    assert type(rres) is timedelta
    assert rres == timedelta(microseconds=1)

    t3 = t1 * 3
    assert type(t3) is WinRTTimeSpan and t3.duration == 3
    rt3 = 3 * t1
    assert type(rt3) is WinRTTimeSpan and rt3.duration == 3

    neg = WinRTTimeSpan(-7) * 2
    assert type(neg) is WinRTTimeSpan and neg.duration == -14
    neg_whole = WinRTTimeSpan(-5) * 2
    assert type(neg_whole) is timedelta and neg_whole == timedelta(microseconds=-1)

    # bool and int/float subclasses match CPython datetime.timedelta.
    assert t1 * True == WinRTTimeSpan(1)
    assert True * t1 == WinRTTimeSpan(1)
    z = t1 * False
    assert type(z) is timedelta and z == timedelta(0)
    assert False * t1 == timedelta(0)
    assert t1 * _IntSub(10) == timedelta(microseconds=1)
    assert _IntSub(10) * t1 == timedelta(microseconds=1)
    assert WinRTTimeSpan(3) * _FloatSub(0.5) == WinRTTimeSpan(2)
    assert _FloatSub(0.5) * WinRTTimeSpan(3) == WinRTTimeSpan(2)

    # Float banker's rounding (round half to even), positive & negative.
    assert WinRTTimeSpan(3) * 0.5 == WinRTTimeSpan(2)
    assert 0.5 * WinRTTimeSpan(3) == WinRTTimeSpan(2)
    r_half = WinRTTimeSpan(1) * 0.5
    assert type(r_half) is timedelta and r_half == timedelta(0)
    assert WinRTTimeSpan(-3) * 0.5 == WinRTTimeSpan(-2)
    assert WinRTTimeSpan(-1) * 0.5 == timedelta(0)
    assert WinRTTimeSpan(5) * 0.5 == WinRTTimeSpan(2)
    assert WinRTTimeSpan(7) * 0.5 == WinRTTimeSpan(4)
    assert WinRTTimeSpan(10) * 0.1 == WinRTTimeSpan(1)

    # Zero ticks with large finite multipliers stays timedelta(0), matching CPython.
    assert WinRTTimeSpan(0) * 1e300 == timedelta(0)
    assert WinRTTimeSpan(0) * (10**30) == timedelta(0)

    # Overflow and non-finite float errors match CPython datetime.timedelta.
    for expr in (
        lambda: WinRTTimeSpan.MAX * 2,
        lambda: 2 * WinRTTimeSpan.MAX,
        lambda: WinRTTimeSpan.MIN * -1,
        lambda: WinRTTimeSpan(1) * (10**30),
        lambda: WinRTTimeSpan(1) * 1e300,
        lambda: WinRTTimeSpan(1) * float("inf"),
        lambda: WinRTTimeSpan(1) * float("-inf"),
        lambda: WinRTTimeSpan(0) * float("inf"),
        lambda: float("inf") * WinRTTimeSpan(1),
    ):
        with pytest.raises(OverflowError):
            expr()

    for expr in (
        lambda: WinRTTimeSpan(1) * float("nan"),
        lambda: float("nan") * WinRTTimeSpan(1),
        lambda: WinRTTimeSpan(0) * float("nan"),
    ):
        with pytest.raises(ValueError):
            expr()

    for expr in (
        lambda: WinRTTimeSpan(1) * "x",
        lambda: "x" * WinRTTimeSpan(1),
        lambda: WinRTTimeSpan(1) * WinRTTimeSpan(1),
        lambda: WinRTTimeSpan(1) * timedelta(seconds=1),
    ):
        with pytest.raises(TypeError):
            expr()


def test_timespan_true_division_tick_exact():
    t1 = WinRTTimeSpan(1)
    us1 = timedelta(microseconds=1)

    # Span / Span and mixed timedelta orders.
    assert t1 / t1 == 1.0 and type(t1 / t1) is float
    assert WinRTTimeSpan(3) / WinRTTimeSpan(2) == 1.5
    assert WinRTTimeSpan(-3) / WinRTTimeSpan(2) == -1.5
    assert us1 / t1 == 10.0 and type(us1 / t1) is float
    assert t1 / us1 == 0.1 and type(t1 / us1) is float
    assert timedelta.max / t1 == pytest.approx(
        (((timedelta.max.days * 86400 + timedelta.max.seconds) * 1_000_000 + timedelta.max.microseconds) * 10) / 1
    )

    # Span / int (banker's rounding across all 4 sign combinations).
    r0 = t1 / 2
    assert type(r0) is timedelta and r0 == timedelta(0)
    assert WinRTTimeSpan(3) / 2 == WinRTTimeSpan(2)
    assert WinRTTimeSpan(-3) / 2 == WinRTTimeSpan(-2)
    assert WinRTTimeSpan(3) / -2 == WinRTTimeSpan(-2)
    assert WinRTTimeSpan(-3) / -2 == WinRTTimeSpan(2)
    assert WinRTTimeSpan(-1) / -2 == timedelta(0)
    assert WinRTTimeSpan(5) / -3 == WinRTTimeSpan(-2)
    assert WinRTTimeSpan(4) / -3 == WinRTTimeSpan(-1)
    r1 = WinRTTimeSpan(10) / 10
    assert type(r1) is WinRTTimeSpan and r1.duration == 1
    assert t1 / True == WinRTTimeSpan(1)
    assert WinRTTimeSpan(10) / _IntSub(10) == WinRTTimeSpan(1)

    # Span / float (exact rational division + banker's rounding).
    assert WinRTTimeSpan(10) / 2.0 == WinRTTimeSpan(5)
    assert WinRTTimeSpan(3) / 2.0 == WinRTTimeSpan(2)
    assert WinRTTimeSpan(3) / -2.0 == WinRTTimeSpan(-2)
    assert t1 / 0.5 == WinRTTimeSpan(2)
    r_ten = t1 / 0.1
    assert type(r_ten) is timedelta and r_ten == us1
    assert WinRTTimeSpan(3) / _FloatSub(2.0) == WinRTTimeSpan(2)
    assert t1 / 1e300 == timedelta(0)
    assert WinRTTimeSpan(0) / 1e-300 == timedelta(0)

    # ZeroDivisionError cases.
    for expr in (
        lambda: t1 / 0,
        lambda: t1 / 0.0,
        lambda: t1 / -0.0,
        lambda: t1 / False,
        lambda: WinRTTimeSpan(0) / 0,
        lambda: WinRTTimeSpan(0) / 0.0,
        lambda: t1 / WinRTTimeSpan(0),
        lambda: t1 / timedelta(0),
        lambda: us1 / WinRTTimeSpan(0),
        lambda: timedelta(0) / WinRTTimeSpan(0),
    ):
        with pytest.raises(ZeroDivisionError):
            expr()

    # Non-finite float & i64 overflow cases match CPython datetime.timedelta.
    for expr in (
        lambda: t1 / float("nan"),
        lambda: WinRTTimeSpan(0) / float("nan"),
    ):
        with pytest.raises(ValueError):
            expr()

    for expr in (
        lambda: t1 / float("inf"),
        lambda: t1 / float("-inf"),
        lambda: WinRTTimeSpan(0) / float("inf"),
        lambda: t1 / 1e-300,
        lambda: WinRTTimeSpan.MIN / -1,
        lambda: WinRTTimeSpan.MIN / -1.0,
        lambda: WinRTTimeSpan.MAX / 0.5,
    ):
        with pytest.raises(OverflowError):
            expr()

    for expr in (
        lambda: 2 / t1,
        lambda: 2.0 / t1,
        lambda: t1 / "x",
        lambda: "x" / t1,
    ):
        with pytest.raises(TypeError):
            expr()


def test_timespan_floordiv_mod_divmod_tick_exact():
    t1 = WinRTTimeSpan(1)
    t3 = WinRTTimeSpan(3)
    us1 = timedelta(microseconds=1)

    # Floor division (//).
    assert t1 // t1 == 1 and type(t1 // t1) is int
    assert us1 // t1 == 10 and type(us1 // t1) is int
    assert us1 // t3 == 3
    assert WinRTTimeSpan(11) // us1 == 1
    assert WinRTTimeSpan(-5) // WinRTTimeSpan(2) == -3
    assert WinRTTimeSpan(5) // WinRTTimeSpan(-2) == -3
    assert WinRTTimeSpan(-1) // us1 == -1
    assert us1 // WinRTTimeSpan(-3) == -4

    r_sub = WinRTTimeSpan(10) // 10
    assert type(r_sub) is WinRTTimeSpan and r_sub.duration == 1
    r_whole = WinRTTimeSpan(20) // 2
    assert type(r_whole) is timedelta and r_whole == us1
    assert WinRTTimeSpan(-5) // 2 == WinRTTimeSpan(-3)
    assert WinRTTimeSpan(5) // -2 == WinRTTimeSpan(-3)
    assert t1 // True == WinRTTimeSpan(1)
    assert WinRTTimeSpan(10) // _IntSub(10) == WinRTTimeSpan(1)

    # Modulo (%).
    m1 = WinRTTimeSpan(11) % us1
    assert type(m1) is WinRTTimeSpan and m1.duration == 1
    m0 = WinRTTimeSpan(10) % us1
    assert type(m0) is timedelta and m0 == timedelta(0)
    rm = us1 % t3
    assert type(rm) is WinRTTimeSpan and rm.duration == 1
    assert WinRTTimeSpan(-5) % WinRTTimeSpan(2) == WinRTTimeSpan(1)
    assert WinRTTimeSpan(5) % WinRTTimeSpan(-2) == WinRTTimeSpan(-1)
    assert WinRTTimeSpan(1) % timedelta.max == WinRTTimeSpan(1)
    assert timedelta.max % WinRTTimeSpan(1) == timedelta(0)

    # divmod.
    q, r = divmod(WinRTTimeSpan(11), us1)
    assert q == 1 and type(r) is WinRTTimeSpan and r.duration == 1
    q, r = divmod(WinRTTimeSpan(20), us1)
    assert q == 2 and type(r) is timedelta and r == timedelta(0)
    q, r = divmod(us1, t3)
    assert q == 3 and type(r) is WinRTTimeSpan and r.duration == 1
    q, r = divmod(WinRTTimeSpan(-5), WinRTTimeSpan(2))
    assert q == -3 and r == WinRTTimeSpan(1)
    q, r = divmod(WinRTTimeSpan(5), WinRTTimeSpan(-2))
    assert q == -3 and r == WinRTTimeSpan(-1)

    # ZeroDivisionError cases.
    for expr in (
        lambda: t1 // 0,
        lambda: t1 // False,
        lambda: t1 // WinRTTimeSpan(0),
        lambda: t1 // timedelta(0),
        lambda: us1 // WinRTTimeSpan(0),
        lambda: t1 % WinRTTimeSpan(0),
        lambda: t1 % timedelta(0),
        lambda: us1 % WinRTTimeSpan(0),
        lambda: divmod(t1, WinRTTimeSpan(0)),
        lambda: divmod(t1, timedelta(0)),
        lambda: divmod(us1, WinRTTimeSpan(0)),
    ):
        with pytest.raises(ZeroDivisionError):
            expr()

    # OverflowError cases.
    for expr in (
        lambda: WinRTTimeSpan.MIN // -1,
        lambda: WinRTTimeSpan(-1) % timedelta.max,
        lambda: divmod(WinRTTimeSpan(-1), timedelta.max),
    ):
        with pytest.raises(OverflowError):
            expr()

    # TypeError cases.
    for expr in (
        lambda: t1 // 1.0,
        lambda: 2 // t1,
        lambda: t1 // "x",
        lambda: t1 % 2,
        lambda: 2 % t1,
        lambda: t1 % 1.0,
        lambda: divmod(t1, 2),
        lambda: divmod(2, t1),
        lambda: divmod(t1, 1.0),
    ):
        with pytest.raises(TypeError):
            expr()


def test_timespan_total_seconds_tick_exact():
    assert WinRTTimeSpan(0).total_seconds() == 0.0
    assert WinRTTimeSpan(1).total_seconds() == 1e-7
    assert WinRTTimeSpan(-1).total_seconds() == -1e-7
    assert WinRTTimeSpan(10).total_seconds() == 1e-6
    assert WinRTTimeSpan(10).total_seconds() == timedelta(microseconds=1).total_seconds()
    assert WinRTTimeSpan(10_000_000).total_seconds() == 1.0
    assert WinRTTimeSpan.MAX.total_seconds() == WinRTTimeSpan.MAX.duration / 10_000_000
    assert WinRTTimeSpan.MIN.total_seconds() == WinRTTimeSpan.MIN.duration / 10_000_000
    assert math.isfinite(WinRTTimeSpan.MAX.total_seconds())
    assert math.isfinite(WinRTTimeSpan.MIN.total_seconds())


def test_timespan_whole_microsecond_parity_with_timedelta():
    samples = [-15, -7, -2, -1, 0, 1, 2, 7, 15]
    for us_a in samples:
        td_a = timedelta(microseconds=us_a)
        wt_a = WinRTTimeSpan(us_a * 10)
        assert wt_a.total_seconds() == td_a.total_seconds()
        for k in (-3, -2, -1, 0, 1, 2, 3):
            assert wt_a * k == td_a * k
            assert k * wt_a == k * td_a
            if k != 0 and us_a % k == 0:
                assert wt_a // k == td_a // k
                assert wt_a / k == td_a / k
        for f in (-2.0, -1.0, 0.0, 1.0, 2.0):
            assert wt_a * f == td_a * f
            assert f * wt_a == f * td_a
        for us_b in samples:
            if us_b == 0:
                continue
            td_b = timedelta(microseconds=us_b)
            wt_b = WinRTTimeSpan(us_b * 10)
            assert wt_a / wt_b == td_a / td_b
            assert wt_a / td_b == td_a / td_b
            assert td_a / wt_b == td_a / td_b
            assert wt_a // wt_b == td_a // td_b
            assert wt_a // td_b == td_a // td_b
            assert td_a // wt_b == td_a // td_b
            assert wt_a % wt_b == td_a % td_b
            assert wt_a % td_b == td_a % td_b
            assert td_a % wt_b == td_a % td_b
            assert divmod(wt_a, wt_b) == divmod(td_a, td_b)
            assert divmod(wt_a, td_b) == divmod(td_a, td_b)
            assert divmod(td_a, wt_b) == divmod(td_a, td_b)

    # Sub-microsecond scaling stays 100ns-exact instead of truncating to microseconds.
    assert WinRTTimeSpan(10) * 0.5 == WinRTTimeSpan(5)
    assert WinRTTimeSpan(10) // 2 == WinRTTimeSpan(5)
    assert WinRTTimeSpan(-150) // -2 == WinRTTimeSpan(75)


def test_timespan_timedelta_subclass_overridden_descriptors_use_base_storage():
    class OverriddenDaysTimedelta(timedelta):
        @property
        def days(self):
            return 42

    rhs = OverriddenDaysTimedelta(microseconds=2)
    assert rhs.days == 42
    assert WinRTTimeSpan(50) / rhs == 2.5
    assert WinRTTimeSpan(50) // rhs == 2
    assert WinRTTimeSpan(50) % rhs == timedelta(microseconds=1)
    assert divmod(WinRTTimeSpan(50), rhs) == (2, timedelta(microseconds=1))
    assert WinRTTimeSpan(1) + rhs == WinRTTimeSpan(21)
    assert WinRTTimeSpan.from_timedelta(rhs) == WinRTTimeSpan(20)


def test_timespan_fake_dunder_class_preserves_reflected_dispatch():
    class FakeInt:
        @property
        def __class__(self):
            return int

        def __rmul__(self, lhs):
            return ("rmul", lhs.duration)

        def __rtruediv__(self, lhs):
            return ("rtruediv", lhs.duration)

        def __rfloordiv__(self, lhs):
            return ("rfloordiv", lhs.duration)

    class FakeFloat:
        @property
        def __class__(self):
            return float

        def __rmul__(self, lhs):
            return ("float-rmul", lhs.duration)

        def __rtruediv__(self, lhs):
            return ("float-rtruediv", lhs.duration)

    class FakeTimedelta:
        @property
        def __class__(self):
            return timedelta

        def __rtruediv__(self, lhs):
            return ("td-rtruediv", lhs.duration)

    t = WinRTTimeSpan(7)
    fake_int = FakeInt()
    assert t.__mul__(fake_int) is NotImplemented
    assert t * fake_int == ("rmul", 7)
    assert t / fake_int == ("rtruediv", 7)
    assert t // fake_int == ("rfloordiv", 7)

    fake_float = FakeFloat()
    assert t.__mul__(fake_float) is NotImplemented
    assert t * fake_float == ("float-rmul", 7)
    assert t / fake_float == ("float-rtruediv", 7)

    fake_td = FakeTimedelta()
    assert t.__truediv__(fake_td) is NotImplemented
    assert t / fake_td == ("td-rtruediv", 7)
    with pytest.raises(TypeError):
        WinRTTimeSpan.from_timedelta(fake_td)


def test_timespan_stubs_mypy_and_pyright(tmp_path):
    positive = tmp_path / "positive.py"
    positive.write_text(
        textwrap.dedent(
            """\
            from datetime import timedelta
            from dynwinrt import WinRTTimeSpan

            t: WinRTTimeSpan = WinRTTimeSpan(1)
            td: timedelta = timedelta(microseconds=1)

            a: timedelta = t * 10
            b: timedelta = 10 * t
            c: timedelta = t * 0.5
            d: timedelta = 0.5 * t
            e: float = t / t
            f: float = t / td
            g: float = td / t
            h: timedelta = t / 2
            i: timedelta = t / 2.0
            j: int = t // t
            k: int = t // td
            l: int = td // t
            m: timedelta = t // 2
            n: timedelta = t % td
            o: timedelta = td % t
            p: tuple[int, timedelta] = divmod(t, td)
            q: tuple[int, timedelta] = divmod(td, t)
            r: float = t.total_seconds()
            """
        ),
        encoding="utf-8",
    )
    negative = tmp_path / "negative.py"
    negative.write_text(
        textwrap.dedent(
            """\
            from dynwinrt import WinRTTimeSpan

            t = WinRTTimeSpan(1)
            _bad1 = t // 1.0  # type: ignore[operator]
            _bad2 = t % 2  # type: ignore[operator]
            _bad3 = 2 / t  # type: ignore[operator]
            _bad4 = 2 // t  # type: ignore[operator]
            _bad5 = divmod(t, 2)  # type: ignore[operator]
            _bad6 = t * t  # type: ignore[operator]
            """
        ),
        encoding="utf-8",
    )

    mypy_pos = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy",
            "--strict",
            "--no-incremental",
            "--cache-dir",
            str(tmp_path / "mypy-cache"),
            str(positive),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert mypy_pos.returncode == 0, mypy_pos.stdout + mypy_pos.stderr

    mypy_neg = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy",
            "--strict",
            "--warn-unused-ignores",
            "--no-incremental",
            "--cache-dir",
            str(tmp_path / "mypy-cache-neg"),
            str(negative),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert mypy_neg.returncode == 0, mypy_neg.stdout + mypy_neg.stderr

    pyright_cmd = None
    env_pyright = os.environ.get("DYNWINRT_PYRIGHT")
    if env_pyright:
        pyright_cmd = [env_pyright]
    elif shutil.which("pyright"):
        pyright_cmd = [shutil.which("pyright")]
    elif importlib.util.find_spec("pyright") is not None:
        pyright_cmd = [sys.executable, "-m", "pyright"]

    if pyright_cmd is None:
        if os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") == "1":
            raise AssertionError("pyright is required (DYNWINRT_REQUIRE_PYRIGHT=1) but was not found")
        return

    pyright_pos = subprocess.run(
        [*pyright_cmd, "--pythonpath", sys.executable, str(positive)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert pyright_pos.returncode == 0, pyright_pos.stdout + pyright_pos.stderr

    # Without type: ignore, every invalid operation must fail pyright.
    negative_raw = tmp_path / "negative_raw.py"
    negative_raw.write_text(
        textwrap.dedent(
            """\
            from dynwinrt import WinRTTimeSpan

            t = WinRTTimeSpan(1)
            _bad1 = t // 1.0
            _bad2 = t % 2
            _bad3 = 2 / t
            _bad4 = 2 // t
            _bad5 = divmod(t, 2)
            _bad6 = t * t
            """
        ),
        encoding="utf-8",
    )
    pyright_neg = subprocess.run(
        [*pyright_cmd, "--pythonpath", sys.executable, str(negative_raw)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert pyright_neg.returncode != 0
    for line_no in range(4, 10):
        assert f":{line_no}:" in pyright_neg.stdout, pyright_neg.stdout + pyright_neg.stderr


def test_import_dynwinrt_stays_lightweight():
    pkg_parent = str(Path(dynwinrt.__file__).resolve().parent.parent)
    env = dict(os.environ)
    env.pop("COVERAGE_PROCESS_START", None)
    # Use -I -B -S so site-packages .pth hooks (such as coverage-python's
    # dynwinrt_coverage.pth, which unconditionally runs `import coverage` and
    # loads `_socket`) cannot pollute sys.modules before `import dynwinrt`.
    result = subprocess.run(
        [
            sys.executable,
            "-I",
            "-B",
            "-S",
            "-c",
            (
                "import sys; "
                "sys.path.insert(0, sys.argv[1]); "
                "assert '_socket' not in sys.modules, '_socket preloaded'; "
                "import dynwinrt; "
                "assert '_socket' not in sys.modules, '_socket imported'; "
                "assert 'importlib.metadata' not in sys.modules, 'importlib.metadata imported'; "
                "assert 'fractions' not in sys.modules, 'fractions imported'; "
                "print('lightweight-ok')"
            ),
            pkg_parent,
        ],
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert "lightweight-ok" in result.stdout
