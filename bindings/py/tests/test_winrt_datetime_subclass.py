# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Subclass, fake-__class__, and fold-ambiguity hardening tests for WinRTDateTime."""

from datetime import datetime, timedelta, timezone, tzinfo
import struct

import pytest

from dynwinrt import RoApartment, WinRTDateTime, WinRTTimeSpan, to_winrt_object, unbox_object
from dynwinrt.dynwinrt import (
    _dynwinrt_datetime_to_ticks,
    _dynwinrt_is_fold_ambiguous,
)


def test_chained_datetime_arithmetic_preserves_ticks():
    epoch = datetime(1601, 1, 1, tzinfo=timezone.utc)
    aligned = WinRTDateTime(1) + WinRTTimeSpan(9)
    plain = epoch + timedelta(microseconds=1)
    assert isinstance(aligned, datetime)
    assert aligned == plain and hash(aligned) == hash(plain)
    assert (aligned + WinRTTimeSpan(1)).universal_time == 11
    assert (WinRTTimeSpan(1) + (WinRTTimeSpan(9) + WinRTDateTime(1))).universal_time == 11
    assert ((WinRTDateTime.from_datetime(epoch) + timedelta(0)) + WinRTTimeSpan(1)).universal_time == 1
    assert ((WinRTDateTime(11) - WinRTTimeSpan(1)) - WinRTTimeSpan(1)).universal_time == 9
    with RoApartment():
        assert unbox_object(to_winrt_object(aligned)) == plain


def test_data_writer_preserves_chained_datetime_ticks(storage_sdk):
    with RoApartment(), storage_sdk.DataWriter() as writer:
        writer.write_date_time(WinRTDateTime(10))
        writer.write_date_time((WinRTDateTime(1) + WinRTTimeSpan(9)) + WinRTTimeSpan(1))
        assert struct.unpack(">qq", writer.detach_buffer().to_bytes()) == (10, 11)


class _OverriddenDateTime(datetime):
    @property
    def year(self):
        return 1999

    @property
    def month(self):
        return 1

    @property
    def day(self):
        return 1

    @property
    def hour(self):
        return 0

    @property
    def minute(self):
        return 0

    @property
    def second(self):
        return 0

    @property
    def microsecond(self):
        return 0

    @property
    def tzinfo(self):
        return None

    def utcoffset(self):
        return timedelta(hours=5)

    def replace(self, *args, **kwargs):
        return datetime(2000, 1, 1)


class _DelegatingOverriddenDateTime(_OverriddenDateTime):
    def __sub__(self, other):
        return NotImplemented


class _NonConstructibleDateTime(datetime):
    def __new__(cls, *args, **kwargs):
        raise RuntimeError("subclass __new__ must not be called")

    def replace(self, *args, **kwargs):
        raise RuntimeError("subclass replace() must not be called")

    def utcoffset(self):
        raise RuntimeError("subclass utcoffset() must not be called")


class _OverriddenDaysTimedelta(timedelta):
    @property
    def days(self):
        return 99


class _FoldAmbiguousTZ(tzinfo):
    def utcoffset(self, dt):
        hours = 2 if (dt is not None and dt.fold) else 1
        return _OverriddenDaysTimedelta(hours=hours)

    def dst(self, dt):
        return timedelta(0)

    def tzname(self, dt):
        return "FOLD"


class _FixedCustomTZ(tzinfo):
    def utcoffset(self, dt):
        return _OverriddenDaysTimedelta(hours=2)

    def dst(self, dt):
        return timedelta(0)

    def tzname(self, dt):
        return "FIXED"


def test_datetime_subclass_overrides_use_native_cpython_payload():
    tz = timezone(timedelta(hours=2))
    plain = datetime(2024, 6, 15, 14, 30, 45, 123456, tzinfo=tz)
    expected_ticks = _dynwinrt_datetime_to_ticks(plain)

    sub = _OverriddenDateTime(2024, 6, 15, 14, 30, 45, 123456, tzinfo=tz)
    # Sanity check that the subclass really overrides everything.
    assert sub.year == 1999
    assert sub.tzinfo is None
    assert sub.utcoffset() == timedelta(hours=5)
    assert sub.replace(tzinfo=None) == datetime(2000, 1, 1)

    assert _dynwinrt_datetime_to_ticks(sub) == expected_ticks
    wdt = WinRTDateTime.from_datetime(sub)
    assert wdt.universal_time == expected_ticks

    # Comparisons (exact, earlier, later, and +/- 1 tick).
    wdt_prev = WinRTDateTime(expected_ticks - 1)
    wdt_next = WinRTDateTime(expected_ticks + 1)
    assert (wdt == sub) is True
    assert (wdt != sub) is False
    assert (wdt_prev == sub) is False
    assert (wdt_prev != sub) is True
    assert (wdt_prev < sub) is True
    assert (wdt_prev <= sub) is True
    assert (wdt <= sub) is True
    assert (wdt >= sub) is True
    assert (wdt_next > sub) is True
    assert (wdt_next >= sub) is True
    assert (wdt < sub) is False
    assert (wdt > sub) is False

    # Subtraction in both operand orders stays 100ns tick-exact.
    assert wdt - sub == timedelta(0)
    assert wdt_next - sub == WinRTTimeSpan(1)
    assert wdt_prev - sub == WinRTTimeSpan(-1)
    assert wdt.__rsub__(sub) == timedelta(0)
    assert wdt_next.__rsub__(sub) == WinRTTimeSpan(-1)
    assert wdt_prev.__rsub__(sub) == WinRTTimeSpan(1)

    delegating = _DelegatingOverriddenDateTime(2024, 6, 15, 14, 30, 45, 123456, tzinfo=tz)
    assert delegating - wdt_prev == WinRTTimeSpan(1)
    assert delegating - wdt_next == WinRTTimeSpan(-1)

    # Non-constructible subclass proves base replace() is never invoked on the subclass.
    non_ctor = datetime.__new__(
        _NonConstructibleDateTime, 2024, 6, 15, 14, 30, 45, 123456, tz
    )
    assert _dynwinrt_datetime_to_ticks(non_ctor) == expected_ticks
    assert WinRTDateTime.from_datetime(non_ctor).universal_time == expected_ticks
    assert (wdt == non_ctor) is True
    assert wdt_next - non_ctor == WinRTTimeSpan(1)
    assert wdt_next.__rsub__(non_ctor) == WinRTTimeSpan(-1)


def test_datetime_subclass_naive_and_aware_truth_uses_native_tzinfo():
    wdt = WinRTDateTime.from_datetime(datetime(2024, 6, 15, 12, 0, tzinfo=timezone.utc))

    # Naive C payload whose subclass overrides utcoffset() and tzinfo to look aware.
    class FakeAwareNaiveSub(datetime):
        @property
        def tzinfo(self):
            return timezone.utc

        def utcoffset(self):
            return timedelta(0)

    naive_sub = FakeAwareNaiveSub(2024, 6, 15, 12, 0)
    assert naive_sub.utcoffset() == timedelta(0)
    with pytest.raises(ValueError, match="timezone-aware"):
        _dynwinrt_datetime_to_ticks(naive_sub)
    with pytest.raises(ValueError, match="timezone-aware"):
        WinRTDateTime.from_datetime(naive_sub)
    assert (wdt == naive_sub) is False
    assert (wdt != naive_sub) is True
    for op in (
        lambda: wdt < naive_sub,
        lambda: wdt <= naive_sub,
        lambda: wdt > naive_sub,
        lambda: wdt >= naive_sub,
        lambda: wdt - naive_sub,
        lambda: wdt.__rsub__(naive_sub),
    ):
        with pytest.raises(TypeError):
            op()

    # Aware C payload whose subclass overrides utcoffset() and tzinfo to return None.
    class FakeNaiveAwareSub(datetime):
        @property
        def tzinfo(self):
            return None

        def utcoffset(self):
            return None

    aware_sub = FakeNaiveAwareSub(2024, 6, 15, 14, 0, tzinfo=timezone(timedelta(hours=2)))
    assert aware_sub.utcoffset() is None
    assert _dynwinrt_datetime_to_ticks(aware_sub) == wdt.universal_time
    assert (wdt == aware_sub) is True
    assert wdt - aware_sub == timedelta(0)
    assert wdt.__rsub__(aware_sub) == timedelta(0)


def test_datetime_subclass_fold_ambiguity_ignores_overrides():
    class LyingFoldSub(_OverriddenDateTime):
        @property
        def tzinfo(self):
            # Lies that tzinfo is fixed UTC so a naive check would skip fold detection.
            return timezone.utc

    fold_tz = _FoldAmbiguousTZ()
    for fold in (0, 1):
        sub_fold = LyingFoldSub(2024, 1, 1, 1, 0, tzinfo=fold_tz, fold=fold)
        assert sub_fold.tzinfo is timezone.utc
        assert _dynwinrt_is_fold_ambiguous(sub_fold) is True
        wdt = WinRTDateTime.from_datetime(sub_fold)
        expected_plain = datetime(2024, 1, 1, 1, 0, tzinfo=fold_tz, fold=fold)
        assert wdt.universal_time == _dynwinrt_datetime_to_ticks(expected_plain)
        assert (wdt == sub_fold) is False
        assert (wdt != sub_fold) is True

    # Non-constructible subclass with fold-dependent tzinfo also works without calling __new__.
    non_ctor_fold = datetime.__new__(
        _NonConstructibleDateTime, 2024, 1, 1, 1, 0, 0, 0, fold_tz, fold=1
    )
    assert _dynwinrt_is_fold_ambiguous(non_ctor_fold) is True
    wdt_nc = WinRTDateTime.from_datetime(non_ctor_fold)
    assert (wdt_nc == non_ctor_fold) is False

    # Non-ambiguous custom tzinfo returning an overridden-days timedelta subclass stays equal.
    fixed_tz = _FixedCustomTZ()
    sub_fixed = LyingFoldSub(2024, 6, 15, 14, 0, tzinfo=fixed_tz)
    assert _dynwinrt_is_fold_ambiguous(sub_fixed) is False
    expected_utc = datetime(2024, 6, 15, 12, 0, tzinfo=timezone.utc)
    wdt_fixed = WinRTDateTime.from_datetime(sub_fixed)
    assert wdt_fixed.universal_time == _dynwinrt_datetime_to_ticks(expected_utc)
    assert (wdt_fixed == sub_fixed) is True
    assert (wdt_fixed != sub_fixed) is False


def test_fake_dunder_class_datetime_preserves_reflected_dispatch():
    class FakeDateTime:
        def __init__(self, advertised):
            self._advertised = advertised

        @property
        def __class__(self):
            return self._advertised

        def __eq__(self, other):
            return ("eq", other.universal_time)

        def __ne__(self, other):
            return ("ne", other.universal_time)

        def __lt__(self, other):
            return ("gt", other.universal_time)

        def __le__(self, other):
            return ("ge", other.universal_time)

        def __gt__(self, other):
            return ("lt", other.universal_time)

        def __ge__(self, other):
            return ("le", other.universal_time)

        def __rsub__(self, other):
            return ("rsub", other.universal_time)

    class FakeDateTimeNoOps:
        @property
        def __class__(self):
            return datetime

    class FakeTimedelta:
        @property
        def __class__(self):
            return timedelta

        def __radd__(self, other):
            return ("td-radd", other.universal_time)

        def __rsub__(self, other):
            return ("td-rsub", other.universal_time)

    wdt = WinRTDateTime(123456789)
    for advertised in (datetime, WinRTDateTime):
        fake = FakeDateTime(advertised)
        assert isinstance(fake, advertised)
        with pytest.raises(TypeError, match="datetime.datetime"):
            WinRTDateTime.from_datetime(fake)
        with pytest.raises(TypeError, match="datetime.datetime"):
            _dynwinrt_datetime_to_ticks(fake)

        assert wdt.__eq__(fake) is NotImplemented
        assert wdt.__ne__(fake) is NotImplemented
        assert wdt.__lt__(fake) is NotImplemented
        assert wdt.__le__(fake) is NotImplemented
        assert wdt.__gt__(fake) is NotImplemented
        assert wdt.__ge__(fake) is NotImplemented
        assert wdt.__sub__(fake) is NotImplemented
        assert wdt.__rsub__(fake) is NotImplemented

        assert (wdt == fake) == ("eq", 123456789)
        assert (wdt != fake) == ("ne", 123456789)
        assert (wdt < fake) == ("lt", 123456789)
        assert (wdt <= fake) == ("le", 123456789)
        assert (wdt > fake) == ("gt", 123456789)
        assert (wdt >= fake) == ("ge", 123456789)
        assert (wdt - fake) == ("rsub", 123456789)

    bare_fake = FakeDateTimeNoOps()
    with pytest.raises(TypeError):
        _ = bare_fake - wdt
    with pytest.raises(TypeError):
        _ = wdt - bare_fake
    with pytest.raises(TypeError):
        _ = wdt < bare_fake

    fake_td = FakeTimedelta()
    assert wdt.__add__(fake_td) is NotImplemented
    assert wdt.__sub__(fake_td) is NotImplemented
    assert (wdt + fake_td) == ("td-radd", 123456789)
    assert (wdt - fake_td) == ("td-rsub", 123456789)

    # A real datetime subclass spoofing __class__ = WinRTDateTime must NOT be
    # treated as WinRTDateTime (no _universal_time read, fold check still runs).
    class RealDatetimeSpoofingWinRT(datetime):
        @property
        def __class__(self):
            return WinRTDateTime

    fold_tz = _FoldAmbiguousTZ()
    spoof = RealDatetimeSpoofingWinRT(2024, 1, 1, 1, 0, tzinfo=fold_tz, fold=0)
    assert isinstance(spoof, WinRTDateTime)
    expected = _dynwinrt_datetime_to_ticks(datetime(2024, 1, 1, 1, 0, tzinfo=fold_tz, fold=0))
    assert _dynwinrt_datetime_to_ticks(spoof) == expected
    wdt_spoof = WinRTDateTime.from_datetime(spoof)
    assert wdt_spoof.universal_time == expected
    assert (wdt_spoof == spoof) is False
    assert (wdt_spoof != spoof) is True
    assert wdt_spoof - spoof == timedelta(0)
    assert wdt_spoof.__rsub__(spoof) == timedelta(0)


def test_winrt_datetime_subclass_overrides_preserve_native_base_payload():
    class OverriddenWinRTDateTime(WinRTDateTime):
        @property
        def year(self):
            return 1999

        @property
        def month(self):
            return 1

        @property
        def day(self):
            return 1

        @property
        def hour(self):
            return 0

        @property
        def minute(self):
            return 0

        @property
        def second(self):
            return 0

        @property
        def microsecond(self):
            return 0

        @property
        def tzinfo(self):
            return None

        def utcoffset(self):
            return None

    base_plain = datetime(2024, 6, 15, 12, 34, 56, 789012, tzinfo=timezone.utc)
    ticks = _dynwinrt_datetime_to_ticks(base_plain) + 3
    sub_wdt = OverriddenWinRTDateTime(ticks)
    assert sub_wdt.year == 1999
    assert sub_wdt.utcoffset() is None

    assert sub_wdt._plain_datetime() == base_plain
    assert sub_wdt.isoformat() == base_plain.isoformat()
    assert sub_wdt.replace(hour=5) == base_plain.replace(hour=5)
    plus_two = timezone(timedelta(hours=2))
    assert sub_wdt.astimezone(plus_two) == base_plain.astimezone(plus_two)

    # Exact 100ns comparisons and subtraction with a WinRTDateTime subclass ignore overridden utcoffset().
    peer = WinRTDateTime(ticks - 3)
    assert (peer == sub_wdt) is False
    assert (WinRTDateTime(ticks) == sub_wdt) is True
    assert sub_wdt - peer == WinRTTimeSpan(3)
    assert peer - sub_wdt == WinRTTimeSpan(-3)
    assert WinRTDateTime.from_datetime(sub_wdt).universal_time == ticks

    # Out-of-range WinRTDateTime subclass still fails closed with OverflowError.
    oor_sub = OverriddenWinRTDateTime(WinRTDateTime.MAX.universal_time)
    for fn in (
        oor_sub._plain_datetime,
        oor_sub.isoformat,
        lambda: oor_sub.replace(hour=1),
        lambda: oor_sub.astimezone(timezone.utc),
    ):
        with pytest.raises(OverflowError):
            fn()


def test_tzinfo_utcoffset_receives_plain_base_datetime_without_subclass_shift():
    class SeasonalDstTZ(tzinfo):
        """+02:00 in Apr..Sep (summer), +01:00 otherwise (winter)."""

        def utcoffset(self, dt):
            if dt is None:
                return None
            return timedelta(hours=2 if 4 <= dt.month <= 9 else 1)

        def dst(self, dt):
            if dt is None:
                return None
            return timedelta(hours=1 if 4 <= dt.month <= 9 else 0)

        def tzname(self, dt):
            return "DST"

    class ReplaceInspectingDstTZ(tzinfo):
        """Calls dt.replace(...) inside utcoffset() before inspecting month."""

        def utcoffset(self, dt):
            if dt is None:
                return None
            month_start = dt.replace(day=1)
            return timedelta(hours=2 if 4 <= month_start.month <= 9 else 1)

        def dst(self, dt):
            return timedelta(0)

    class SubMonthOverride(datetime):
        @property
        def month(self):
            return 1

    class SubFoldOverride(datetime):
        @property
        def fold(self):
            return 1

    class SubReplaceOverride(datetime):
        def replace(self, *args, **kwargs):
            return datetime(2000, 1, 1)

    class SubThrowingReplace(datetime):
        def replace(self, *args, **kwargs):
            raise RuntimeError("subclass replace() must not be called")

    class DelegatingThrowingReplace(SubThrowingReplace):
        def __sub__(self, other):
            return NotImplemented

    utc_12 = datetime(2024, 6, 15, 12, 0, tzinfo=timezone.utc)
    utc_13 = datetime(2024, 6, 15, 13, 0, tzinfo=timezone.utc)
    ticks_12 = _dynwinrt_datetime_to_ticks(utc_12)
    wdt_12 = WinRTDateTime.from_datetime(utc_12)
    wdt_13 = WinRTDateTime.from_datetime(utc_13)

    # 1. Subclass overriding .month must NOT cause a 1-hour shift in ticks or subtraction,
    # and must keep symmetric equality and dictionary/hash consistency for both fold values.
    dst_tz = SeasonalDstTZ()
    for fold in (0, 1):
        sub_month = SubMonthOverride(2024, 6, 15, 14, 0, tzinfo=dst_tz, fold=fold)
        assert sub_month.month == 1
        assert _dynwinrt_datetime_to_ticks(sub_month) == ticks_12
        w_month = WinRTDateTime.from_datetime(sub_month)
        assert w_month.universal_time == ticks_12
        assert w_month - sub_month == timedelta(0)
        assert w_month.__rsub__(sub_month) == timedelta(0)
        assert hash(w_month) != hash(sub_month)
        assert (w_month == sub_month) is False
        assert (sub_month == w_month) is False
        assert (w_month != sub_month) is True
        assert (sub_month != w_month) is True
        assert (wdt_13 == sub_month) is False
        assert (wdt_13 != sub_month) is True
        assert {w_month: "hit"}.get(sub_month) is None
        assert {sub_month: "hit"}.get(w_month) is None
        assert len({w_month, sub_month}) == 2

    # 2. Subclass overriding .fold must NOT shift fold=0 timestamps by 1 hour.
    fold_tz = _FoldAmbiguousTZ()
    plain_fold0 = datetime(2024, 1, 1, 1, 0, tzinfo=fold_tz, fold=0)
    ticks_fold0 = _dynwinrt_datetime_to_ticks(plain_fold0)
    sub_fold = SubFoldOverride(2024, 1, 1, 1, 0, tzinfo=fold_tz, fold=0)
    assert sub_fold.fold == 1
    assert _dynwinrt_datetime_to_ticks(sub_fold) == ticks_fold0
    wdt_fold0 = WinRTDateTime.from_datetime(sub_fold)
    assert wdt_fold0.universal_time == ticks_fold0
    assert wdt_fold0 - sub_fold == timedelta(0)
    assert wdt_fold0.__rsub__(sub_fold) == timedelta(0)
    assert (wdt_fold0 == sub_fold) is False
    assert (sub_fold == wdt_fold0) is False
    assert (wdt_fold0 != sub_fold) is True
    assert (sub_fold != wdt_fold0) is True

    # 3. Subclass overriding or raising in .replace() must NOT affect ticks or subtraction
    # for a tzinfo calling dt.replace(...), and equality must return False without raising.
    replace_tz = ReplaceInspectingDstTZ()
    sub_replace = SubReplaceOverride(2024, 6, 15, 14, 0, tzinfo=replace_tz)
    assert _dynwinrt_datetime_to_ticks(sub_replace) == ticks_12
    assert WinRTDateTime.from_datetime(sub_replace).universal_time == ticks_12
    assert wdt_12 - sub_replace == timedelta(0)
    assert wdt_12.__rsub__(sub_replace) == timedelta(0)
    assert hash(wdt_12) != hash(sub_replace)
    assert (wdt_12 == sub_replace) is False
    assert (sub_replace == wdt_12) is False
    assert (wdt_12 != sub_replace) is True
    assert (wdt_13 == sub_replace) is False
    assert {wdt_12: "hit"}.get(sub_replace) is None
    assert len({wdt_12, sub_replace}) == 2

    throwing = SubThrowingReplace(2024, 6, 15, 14, 0, tzinfo=replace_tz)
    w_throwing = WinRTDateTime.from_datetime(throwing)
    assert w_throwing.universal_time == ticks_12
    assert (w_throwing == throwing) is False
    assert (w_throwing != throwing) is True
    assert (w_throwing < throwing) is False
    assert (w_throwing <= throwing) is True
    assert (w_throwing > throwing) is False
    assert (w_throwing >= throwing) is True
    assert w_throwing - throwing == timedelta(0)
    assert w_throwing.__rsub__(throwing) == timedelta(0)

    delegating_throwing = DelegatingThrowingReplace(2024, 6, 15, 14, 0, tzinfo=replace_tz)
    assert delegating_throwing - w_throwing == timedelta(0)
    assert WinRTDateTime(ticks_12 + 1) - delegating_throwing == WinRTTimeSpan(1)
    assert delegating_throwing - WinRTDateTime(ticks_12 - 1) == WinRTTimeSpan(1)
    assert (w_throwing == delegating_throwing) is False
    assert (w_throwing != delegating_throwing) is True

    # 4. Fold-diverging month overrides (both fold=1 diverging at fold=0 and fold=0 diverging at fold=1)
    # stay symmetric with CPython's datetime.__eq__ and inherited __hash__.
    class Fold0MonthDivergeTZ(tzinfo):
        def utcoffset(self, dt):
            if dt is None:
                return None
            if dt.month == 6 and dt.fold == 0:
                return timedelta(hours=1)
            return timedelta(hours=2)

        def dst(self, dt):
            return timedelta(0)

    class Fold1MonthDivergeTZ(tzinfo):
        def utcoffset(self, dt):
            if dt is None:
                return None
            if dt.month == 6 and dt.fold == 1:
                return timedelta(hours=1)
            return timedelta(hours=2)

        def dst(self, dt):
            return timedelta(0)

    class SubMonth6(datetime):
        @property
        def month(self):
            return 6

    wdt_jul12 = WinRTDateTime.from_datetime(datetime(2024, 7, 15, 12, 0, tzinfo=timezone.utc))

    sub_f1 = SubMonth6(2024, 7, 15, 14, 0, tzinfo=Fold0MonthDivergeTZ(), fold=1)
    assert _dynwinrt_datetime_to_ticks(sub_f1) == wdt_jul12.universal_time
    assert hash(sub_f1) != hash(wdt_jul12)
    assert (wdt_jul12 == sub_f1) is False
    assert (sub_f1 == wdt_jul12) is False
    assert (wdt_jul12 != sub_f1) is True
    assert {wdt_jul12: "hit"}.get(sub_f1) is None
    assert len({wdt_jul12, sub_f1}) == 2

    sub_f0 = SubMonth6(2024, 7, 15, 14, 0, tzinfo=Fold1MonthDivergeTZ(), fold=0)
    assert _dynwinrt_datetime_to_ticks(sub_f0) == wdt_jul12.universal_time
    assert (wdt_jul12 == sub_f0) is False
    assert (sub_f0 == wdt_jul12) is False
    assert (wdt_jul12 != sub_f0) is True

    # 5. Plain aware datetime with SeasonalDstTZ compares equal, hashes identically, and hits dicts.
    plain_summer = datetime(2024, 6, 15, 14, 0, tzinfo=dst_tz)
    assert _dynwinrt_datetime_to_ticks(plain_summer) == ticks_12
    assert hash(plain_summer) == hash(wdt_12)
    assert (wdt_12 == plain_summer) is True
    assert (plain_summer == wdt_12) is True
    assert {wdt_12: "hit"}[plain_summer] == "hit"
    assert {plain_summer: "hit"}[wdt_12] == "hit"
    assert len({wdt_12, plain_summer}) == 1


def test_winrt_datetime_eq_ignores_subclass_hash_and_allows_unhashable_subclasses():
    class Fixed(tzinfo):
        def utcoffset(self, dt):
            return timedelta(hours=2)

        def dst(self, dt):
            return timedelta(0)

    class SubDT(datetime):
        pass

    class UnhashableSubDT(datetime):
        __hash__ = None  # type: ignore[assignment]

    class UnhashableWinRTDateTime(WinRTDateTime):
        __hash__ = None  # type: ignore[assignment]

    class CustomHashWinRTDateTime(WinRTDateTime):
        def __hash__(self):
            return 1234567

    class RaisingHashWinRTDateTime(WinRTDateTime):
        def __hash__(self):
            raise AssertionError("__hash__ must not be called during equality")

    for fold in (0, 1):
        d = SubDT(2024, 6, 15, 14, 0, tzinfo=Fixed(), fold=fold)

        # Unhashable WinRTDateTime subclass compares cleanly without invoking __hash__.
        w_unhashable = UnhashableWinRTDateTime.from_datetime(d)
        with pytest.raises(TypeError, match="unhashable"):
            hash(w_unhashable)
        assert (w_unhashable == d) is True
        assert (w_unhashable != d) is False
        assert (d == w_unhashable) is True
        assert (d != w_unhashable) is False

        # Unhashable sibling datetime subclass compares cleanly in both directions.
        d_unhashable = UnhashableSubDT(2024, 6, 15, 14, 0, tzinfo=Fixed(), fold=fold)
        with pytest.raises(TypeError, match="unhashable"):
            hash(d_unhashable)
        w_for_unhashable = WinRTDateTime.from_datetime(d_unhashable)
        assert (w_for_unhashable == d_unhashable) is True
        assert (w_for_unhashable != d_unhashable) is False
        assert (d_unhashable == w_for_unhashable) is True
        assert (d_unhashable != w_for_unhashable) is False

        # Custom and raising __hash__ on a WinRTDateTime subclass must not alter or break equality.
        w_custom = CustomHashWinRTDateTime.from_datetime(d)
        assert hash(w_custom) == 1234567
        assert hash(w_custom) != hash(d)
        assert (w_custom == d) is True
        assert (w_custom != d) is False
        assert (d == w_custom) is True

        w_raising = RaisingHashWinRTDateTime.from_datetime(d)
        assert (w_raising == d) is True
        assert (w_raising != d) is False
        assert (d == w_raising) is True

        # Even if a custom __hash__ collides with hash(d), unequal timestamps stay False.
        d_hash = hash(d)

        class CollidingHashWinRTDateTime(WinRTDateTime):
            def __hash__(self):
                return d_hash

        w_different = CollidingHashWinRTDateTime(w_custom.universal_time + 1)
        assert hash(w_different) == hash(d)
        assert (w_different == d) is False
        assert (w_different != d) is True

        # Compliant hashable WinRTDateTime and SubDT satisfy symmetry, hash parity, and dict lookup.
        w_plain = WinRTDateTime.from_datetime(d)
        assert (w_plain == d) is True
        assert (d == w_plain) is True
        assert hash(w_plain) == hash(d)
        assert {w_plain: "hit"}[d] == "hit"
        assert {d: "hit"}[w_plain] == "hit"
        assert len({w_plain, d}) == 1
