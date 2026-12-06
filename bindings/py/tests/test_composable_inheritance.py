# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""End-to-end Python runtime tests for generalized composable subclassing (D09),
protected composable constructors (D10), super() base dispatch via cast_base(),
GC cycle-breaking / native retention, GIL release, and self-release UAF safety."""

from __future__ import annotations

from contextvars import ContextVar
import gc
import sys
import threading
import weakref

import pytest

import dynwinrt
from dynwinrt import (
    DynWinRTArray,
    DynWinRTCompositionOwner,
    DynWinRTImplementationMethod,
    DynWinRTInterfacePlan,
    DynWinRTMethodSig,
    DynWinRTOverrideInterface,
    DynWinRTStruct,
    DynWinRTType,
    DynWinRTValue,
    WinGUID,
    projected_lifetime_scope,
    release_projected,
    ro_initialize,
)

ro_initialize(1)

_TestComposablePanelFixture = getattr(
    dynwinrt.dynwinrt, "_TestComposablePanelFixture", None
)
pytestmark = pytest.mark.skipif(
    _TestComposablePanelFixture is None,
    reason="requires dynwinrt built with --features test-hooks",
)


class Size:
    __slots__ = ("width", "height")

    def __init__(self, width: float = 0.0, height: float = 0.0) -> None:
        self.width = float(width)
        self.height = float(height)

    def __eq__(self, other: object) -> bool:
        return (
            isinstance(other, Size)
            and self.width == other.width
            and self.height == other.height
        )

    def __repr__(self) -> str:
        return f"Size(width={self.width!r}, height={self.height!r})"


_SIZE_TYPE = DynWinRTType.struct_type(
    "Windows.Foundation.Size",
    [DynWinRTType.f32_type(), DynWinRTType.f32_type()],
)
_I32_ARRAY_TYPE = DynWinRTType.array_type(DynWinRTType.i32_type())


def _pack_size(value: Size) -> DynWinRTValue:
    if not isinstance(value, Size):
        raise TypeError("expected Size")
    s = DynWinRTStruct.create(_SIZE_TYPE)
    s.set_f32(0, value.width)
    s.set_f32(1, value.height)
    return s.to_value()


def _unpack_size(value: DynWinRTValue) -> Size:
    s = value.as_struct()
    return Size(s.get_f32(0), s.get_f32(1))


def _register_fixture_interfaces():
    iid_panel = _TestComposablePanelFixture.iid_panel()
    iid_overrides = _TestComposablePanelFixture.iid_overrides()
    iid_factory = _TestComposablePanelFixture.iid_factory()

    factory_reg = (
        DynWinRTType.register_interface("Tests.IPanelFactory", iid_factory)
        .add_method(
            "CreateInstance",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.object())
            .add_out(DynWinRTType.object())
            .add_out(DynWinRTType.object()),
        )
        .add_method(
            "CreateInstanceWithTag",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_in(DynWinRTType.object())
            .add_out(DynWinRTType.object())
            .add_out(DynWinRTType.object()),
        )
    )
    panel_reg = (
        DynWinRTType.register_interface("Tests.IComposablePanel", iid_panel)
        .add_method("get_Tag", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
        .add_method(
            "TriggerMeasure",
            DynWinRTMethodSig().add_in(_SIZE_TYPE).add_out(_SIZE_TYPE),
        )
        .add_method(
            "TriggerArrange",
            DynWinRTMethodSig().add_in(_SIZE_TYPE).add_out(_SIZE_TYPE),
        )
        .add_method("TriggerApplyTemplate", DynWinRTMethodSig())
        .add_method(
            "TriggerGoToState",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_in(DynWinRTType.bool_type())
            .add_out(DynWinRTType.bool_type()),
        )
        .add_method(
            "TriggerSlot15",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.i32_type())
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.hstring()),
        )
        .add_method(
            "TriggerTransformArray",
            DynWinRTMethodSig().add_in(_I32_ARRAY_TYPE).add_out(_I32_ARRAY_TYPE),
        )
        .add_method(
            "TriggerEchoObject",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.object())
            .add_out(DynWinRTType.object()),
        )
    )
    overrides_reg = (
        DynWinRTType.register_interface("Tests.IPanelOverrides", iid_overrides)
        .add_method(
            "MeasureOverride",
            DynWinRTMethodSig().add_in(_SIZE_TYPE).add_out(_SIZE_TYPE),
        )
        .add_method(
            "ArrangeOverride",
            DynWinRTMethodSig().add_in(_SIZE_TYPE).add_out(_SIZE_TYPE),
        )
        .add_method("OnApplyTemplate", DynWinRTMethodSig())
        .add_method(
            "GoToElementStateCore",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_in(DynWinRTType.bool_type())
            .add_out(DynWinRTType.bool_type()),
        )
        .add_method("Reserved10", DynWinRTMethodSig().add_out(DynWinRTType.i32_type()))
        .add_method("Reserved11", DynWinRTMethodSig().add_out(DynWinRTType.i32_type()))
        .add_method("Reserved12", DynWinRTMethodSig().add_out(DynWinRTType.i32_type()))
        .add_method("Reserved13", DynWinRTMethodSig().add_out(DynWinRTType.i32_type()))
        .add_method("Reserved14", DynWinRTMethodSig().add_out(DynWinRTType.i32_type()))
        .add_method(
            "FormatAtSlot15",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.i32_type())
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.hstring()),
        )
        .add_method(
            "TransformArray",
            DynWinRTMethodSig().add_in(_I32_ARRAY_TYPE).add_out(_I32_ARRAY_TYPE),
        )
        .add_method(
            "EchoObject",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.object())
            .add_out(DynWinRTType.object()),
        )
    )
    overrides_plan = DynWinRTInterfacePlan.create(
        "Tests.IPanelOverrides",
        DynWinRTType.interface(iid_overrides),
        [
            DynWinRTImplementationMethod(
                "MeasureOverride",
                6,
                DynWinRTMethodSig().add_in(_SIZE_TYPE).add_out(_SIZE_TYPE),
            ),
            DynWinRTImplementationMethod(
                "ArrangeOverride",
                7,
                DynWinRTMethodSig().add_in(_SIZE_TYPE).add_out(_SIZE_TYPE),
            ),
            DynWinRTImplementationMethod("OnApplyTemplate", 8, DynWinRTMethodSig()),
            DynWinRTImplementationMethod(
                "GoToElementStateCore",
                9,
                DynWinRTMethodSig()
                .add_in(DynWinRTType.hstring())
                .add_in(DynWinRTType.bool_type())
                .add_out(DynWinRTType.bool_type()),
            ),
            DynWinRTImplementationMethod(
                "Reserved10", 10, DynWinRTMethodSig().add_out(DynWinRTType.i32_type())
            ),
            DynWinRTImplementationMethod(
                "Reserved11", 11, DynWinRTMethodSig().add_out(DynWinRTType.i32_type())
            ),
            DynWinRTImplementationMethod(
                "Reserved12", 12, DynWinRTMethodSig().add_out(DynWinRTType.i32_type())
            ),
            DynWinRTImplementationMethod(
                "Reserved13", 13, DynWinRTMethodSig().add_out(DynWinRTType.i32_type())
            ),
            DynWinRTImplementationMethod(
                "Reserved14", 14, DynWinRTMethodSig().add_out(DynWinRTType.i32_type())
            ),
            DynWinRTImplementationMethod(
                "FormatAtSlot15",
                15,
                DynWinRTMethodSig()
                .add_in(DynWinRTType.i32_type())
                .add_in(DynWinRTType.hstring())
                .add_out(DynWinRTType.hstring()),
            ),
            DynWinRTImplementationMethod(
                "TransformArray",
                16,
                DynWinRTMethodSig().add_in(_I32_ARRAY_TYPE).add_out(_I32_ARRAY_TYPE),
            ),
            DynWinRTImplementationMethod(
                "EchoObject",
                17,
                DynWinRTMethodSig()
                .add_in(DynWinRTType.object())
                .add_out(DynWinRTType.object()),
            ),
        ],
        [],
    )
    return (
        iid_panel,
        iid_overrides,
        iid_factory,
        factory_reg,
        panel_reg,
        overrides_reg,
        overrides_plan,
    )


def _make_panel_base_class(fixture, *, protected_only: bool = True):
    (
        iid_panel,
        iid_overrides,
        _iid_factory,
        factory_reg,
        panel_reg,
        overrides_reg,
        overrides_plan,
    ) = _register_fixture_interfaces()

    override_slot_map = {
        "measure_override": 6,
        "arrange_override": 7,
        "on_apply_template": 8,
        "go_to_element_state_core": 9,
        "format_at_slot_15": 15,
        "transform_array": 16,
        "echo_object": 17,
    }

    class ComposablePanel:
        _dynwinrt_runtime_class_type = True
        _dynwinrt_default_iid = iid_panel

        def __new__(cls, *args, **kwargs):
            if cls is ComposablePanel and protected_only:
                raise TypeError(
                    "ComposablePanel cannot be constructed directly; subclass it to use its protected constructor"
                )
            return super().__new__(cls)

        def __init__(self, tag: str | None = None):
            is_sub = type(self) is not ComposablePanel
            if protected_only and not is_sub:
                raise TypeError(
                    "ComposablePanel cannot be constructed directly; subclass it to use its protected constructor"
                )
            overridden_names = set()
            if is_sub:
                for typ in type(self).__mro__:
                    if typ is ComposablePanel:
                        break
                    overridden_names.update(typ.__dict__)
            overridden_slots = sorted(
                slot
                for name, slot in override_slot_map.items()
                if name in overridden_names
            )
            override_interfaces = []
            if overridden_slots:
                target = self

                def dispatch(slot: int, args: list[DynWinRTValue]):
                    if slot == 6:
                        return [_pack_size(target.measure_override(_unpack_size(args[0])))]
                    if slot == 7:
                        return [_pack_size(target.arrange_override(_unpack_size(args[0])))]
                    if slot == 8:
                        target.on_apply_template()
                        return []
                    if slot == 9:
                        res = target.go_to_element_state_core(
                            args[0].to_string(), args[1].to_bool()
                        )
                        return [DynWinRTValue.from_bool(res)]
                    if slot == 15:
                        res = target.format_at_slot_15(
                            args[0].to_int(), args[1].to_string()
                        )
                        return [DynWinRTValue.from_hstring(res)]
                    if slot == 16:
                        items = [v.to_int() for v in args[0].as_array().to_values()]
                        out = target.transform_array(items)
                        return [
                            DynWinRTArray.from_object_values(
                                [DynWinRTValue.from_i32(x) for x in out],
                                DynWinRTType.i32_type(),
                            ).to_value()
                        ]
                    if slot == 17:
                        res = target.echo_object(None if args[0].is_null() else args[0])
                        return [DynWinRTValue.null_value() if res is None else res]
                    raise ValueError(f"unknown slot {slot}")

                override_interfaces.append(
                    DynWinRTOverrideInterface.from_plan(
                        overrides_plan, overridden_slots, dispatch
                    )
                )

            factory = fixture.factory()
            try:
                if tag is None:
                    obj, owner = factory_reg.method(6).invoke_composed_with_plan(
                        factory, [], 0, 0, 1, True, override_interfaces
                    )
                else:
                    obj, owner = factory_reg.method(7).invoke_composed_with_plan(
                        factory,
                        [DynWinRTValue.from_hstring(tag)],
                        1,
                        0,
                        1,
                        True,
                        override_interfaces,
                    )
            finally:
                factory.release()
            self._obj = obj.cast(iid_panel)
            if self._obj is not obj:
                self._obj._transfer_composition_gc(obj)
                obj.release()
            if owner is not None:
                self._dynwinrt_composition_owner = owner
            dynwinrt.dynwinrt._dynwinrt_track_projected(self, "Tests.ComposablePanel")

        @property
        def tag(self) -> str:
            return panel_reg.method(6).invoke(self._obj, []).to_string()

        def trigger_measure(self, size: Size) -> Size:
            return _unpack_size(panel_reg.method(7).invoke(self._obj, [_pack_size(size)]))

        def trigger_arrange(self, size: Size) -> Size:
            return _unpack_size(panel_reg.method(8).invoke(self._obj, [_pack_size(size)]))

        def trigger_apply_template(self) -> None:
            panel_reg.method(9).invoke(self._obj, [])

        def trigger_go_to_state(self, state: str, use_transitions: bool) -> bool:
            return panel_reg.method(10).invoke(
                self._obj,
                [
                    DynWinRTValue.from_hstring(state),
                    DynWinRTValue.from_bool(use_transitions),
                ],
            ).to_bool()

        def trigger_slot15(self, code: int, text: str) -> str:
            return panel_reg.method(11).invoke(
                self._obj,
                [DynWinRTValue.from_i32(code), DynWinRTValue.from_hstring(text)],
            ).to_string()

        def trigger_transform_array(self, values: list[int]) -> list[int]:
            arr = DynWinRTArray.from_object_values(
                [DynWinRTValue.from_i32(x) for x in values], DynWinRTType.i32_type()
            ).to_value()
            res = panel_reg.method(12).invoke(self._obj, [arr])
            return [v.to_int() for v in res.as_array().to_values()]

        def trigger_echo_object(self, value: DynWinRTValue | None) -> DynWinRTValue | None:
            res = panel_reg.method(13).invoke(
                self._obj, [DynWinRTValue.null_value() if value is None else value]
            )
            return None if res.is_null() else res

        # Base overridable methods using cast_base() -> super() works without recursion!
        def measure_override(self, available_size: Size) -> Size:
            res = overrides_reg.method(6).invoke_all(
                self._obj.cast_base(iid_overrides), [_pack_size(available_size)]
            )
            return _unpack_size(res[0])

        def arrange_override(self, final_size: Size) -> Size:
            res = overrides_reg.method(7).invoke_all(
                self._obj.cast_base(iid_overrides), [_pack_size(final_size)]
            )
            return _unpack_size(res[0])

        def on_apply_template(self) -> None:
            overrides_reg.method(8).invoke_all(self._obj.cast_base(iid_overrides), [])

        def go_to_element_state_core(self, state_name: str, use_transitions: bool) -> bool:
            res = overrides_reg.method(9).invoke_all(
                self._obj.cast_base(iid_overrides),
                [
                    DynWinRTValue.from_hstring(state_name),
                    DynWinRTValue.from_bool(use_transitions),
                ],
            )
            return res[0].to_bool()

        def format_at_slot_15(self, code: int, text: str) -> str:
            res = overrides_reg.method(15).invoke_all(
                self._obj.cast_base(iid_overrides),
                [DynWinRTValue.from_i32(code), DynWinRTValue.from_hstring(text)],
            )
            return res[0].to_string()

        def transform_array(self, values: list[int]) -> list[int]:
            arr = DynWinRTArray.from_object_values(
                [DynWinRTValue.from_i32(x) for x in values], DynWinRTType.i32_type()
            ).to_value()
            res = overrides_reg.method(16).invoke_all(
                self._obj.cast_base(iid_overrides), [arr]
            )
            return [v.to_int() for v in res[0].as_array().to_values()]

        def echo_object(self, value: DynWinRTValue | None) -> DynWinRTValue | None:
            res = overrides_reg.method(17).invoke_all(
                self._obj.cast_base(iid_overrides),
                [DynWinRTValue.null_value() if value is None else value],
            )
            return None if res[0].is_null() else res[0]

    return ComposablePanel


def test_protected_composable_constructor_blocks_direct_and_supports_multilevel_super():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)

    with pytest.raises(TypeError, match="cannot be constructed directly"):
        Panel()

    class BasePanel(Panel):
        def __init__(self, tag: str) -> None:
            super().__init__(tag)
            self.measure_calls = 0

        def measure_override(self, available_size: Size) -> Size:
            self.measure_calls += 1
            base = super().measure_override(available_size)
            return Size(base.width + 10.0, base.height + 20.0)

        def go_to_element_state_core(self, state_name: str, use_transitions: bool) -> bool:
            return state_name == "Custom" or super().go_to_element_state_core(
                state_name, use_transitions
            )

        def format_at_slot_15(self, code: int, text: str) -> str:
            return f"py:{super().format_at_slot_15(code, text)}"

        def transform_array(self, values: list[int]) -> list[int]:
            base = super().transform_array(values)
            return [x + 1 for x in base]

    class DerivedPanel(BasePanel):
        def measure_override(self, available_size: Size) -> Size:
            mid = super().measure_override(available_size)
            return Size(mid.width * 2.0, mid.height * 2.0)

    with projected_lifetime_scope():
        panel = DerivedPanel("wave3-3")
        assert panel.tag == "wave3-3"

        # 2-level super(): base (80*0.5, 40*0.5) = (40, 20) -> BasePanel (+10,+20)=(50,40) -> Derived (*2)=(100,80)
        assert panel.trigger_measure(Size(80.0, 40.0)) == Size(100.0, 80.0)
        assert panel.measure_calls == 1
        assert fixture.base_measure_calls == 1

        # Un-overridden slots forward bit-exactly to inner!
        assert panel.trigger_arrange(Size(12.0, 34.0)) == Size(13.0, 36.0)
        assert fixture.base_arrange_calls == 1
        panel.trigger_apply_template()
        assert fixture.base_apply_template_calls == 1

        # HSTRING + bool -> bool (previously unsupported!) + super() fallback
        assert panel.trigger_go_to_state("Custom", False) is True
        assert panel.trigger_go_to_state("Pressed", True) is True
        assert panel.trigger_go_to_state("", True) is False
        assert fixture.base_go_to_state_calls == 2

        # Slot 15 (>8 slots!) + super()
        assert panel.trigger_slot15(42, "ok") == "py:base:42:ok"
        assert fixture.base_slot15_calls == 1

        # Array i32[] -> i32[] + super()
        assert panel.trigger_transform_array([1, 2, 3]) == [3, 5, 7]
        assert fixture.base_array_calls == 1

        # Un-overridden EchoObject forwards directly to inner
        factory_probe = fixture.factory()
        echoed = panel.trigger_echo_object(factory_probe)
        assert echoed is not None
        assert echoed.identity_raw() == factory_probe.identity_raw()
        assert fixture.base_object_calls == 1

    # Scope closed -> deterministic release of inner!
    assert fixture.inner_drops == 1


def test_self_release_during_python_override_callback_does_not_uaf():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)

    observed = {}

    class SelfReleasingPanel(Panel):
        def measure_override(self, available_size: Size) -> Size:
            # Drop the sole Python/COM reference to self while inside the override!
            owner = self._dynwinrt_composition_owner
            release_projected(self)
            # DynamicOuter MUST stay pinned until this callback returns!
            observed["alive_in_callback"] = owner.is_alive
            observed["drops_in_callback"] = fixture.inner_drops
            return Size(available_size.width + 5.0, available_size.height + 6.0)

    panel = SelfReleasingPanel("uaf-test")
    owner = panel._dynwinrt_composition_owner
    assert isinstance(owner, DynWinRTCompositionOwner)

    # Invoke directly on the raw local override interface so no extra native stack frame holds outer
    iid_overrides = _TestComposablePanelFixture.iid_overrides()
    overrides_reg = _register_fixture_interfaces()[5]
    raw_override = panel._obj.cast(iid_overrides)
    # Release panel._obj first? No, self._obj is released inside callback; release raw_override too!
    # We'll invoke through panel.trigger_measure while panel._obj is the only external owner:
    raw_override.release()

    result = panel.trigger_measure(Size(10.0, 20.0))
    assert result == Size(15.0, 26.0)
    assert observed["alive_in_callback"] is True
    assert observed["drops_in_callback"] == 0
    assert not owner.is_alive
    assert fixture.inner_drops == 1


def test_gc_breaks_standalone_cycle_and_keeps_native_retained_subclass_alive():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)

    # 1. Standalone Python subclass collects cleanly via cyclic GC without manual release.
    class EphemeralPanel(Panel):
        def __init__(self, label: str) -> None:
            super().__init__(label)
            self.label = label
            self.calls = 0

        def measure_override(self, available_size: Size) -> Size:
            self.calls += 1
            return Size(available_size.width + self.calls, available_size.height)

    standalone = EphemeralPanel("standalone")
    standalone_ref = weakref.ref(standalone)
    del standalone
    gc.collect()
    assert standalone_ref() is None
    assert fixture.inner_drops == 1

    # 2. Subclass retained by a native COM reference stays alive across gc.collect(),
    #    preserves Python instance state during callbacks, and cleans up after native release!
    iid_panel = _TestComposablePanelFixture.iid_panel()
    panel_reg = _register_fixture_interfaces()[4]
    retained = EphemeralPanel("native-held")
    retained_ref = weakref.ref(retained)
    native_ref = retained._obj.cast(iid_panel)
    del retained
    gc.collect()
    assert retained_ref() is not None, "Native-retained Python subclass was prematurely collected!"
    assert fixture.inner_drops == 1

    # Native calls MeasureOverride twice -> Python state (`self.calls`) stays intact!
    r1 = _unpack_size(panel_reg.method(7).invoke(native_ref, [_pack_size(Size(10.0, 20.0))]))
    r2 = _unpack_size(panel_reg.method(7).invoke(native_ref, [_pack_size(Size(10.0, 20.0))]))
    assert r1 == Size(11.0, 20.0)
    assert r2 == Size(12.0, 20.0)
    assert retained_ref().label == "native-held"
    assert retained_ref().calls == 2

    # Once native drops its reference, GC breaks the cycle cleanly!
    native_ref.release()
    gc.collect()
    assert retained_ref() is None
    assert fixture.inner_drops == 2


def test_contextvars_async_rejection_disconnect_and_legacy_shim():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)

    ctx_var: ContextVar[str] = ContextVar("composable_ctx", default="unset")
    token = ctx_var.set("captured-at-init")
    captured = []

    class ContextPanel(Panel):
        def on_apply_template(self) -> None:
            captured.append(ctx_var.get())

    panel = ContextPanel("ctx")
    ctx_var.reset(token)
    ctx_var.set("mutated-after-init")

    panel.trigger_apply_template()
    assert captured == ["captured-at-init"]

    # Foreign thread calling overridden slot fails with RPC_E_WRONG_THREAD,
    # while un-overridden agile forwarded slot succeeds!
    errors = []
    forwarded_ok = []

    def worker():
        try:
            panel.trigger_apply_template()
        except OSError as exc:
            errors.append(exc.winerror)
        forwarded_ok.append(panel.trigger_arrange(Size(3.0, 4.0)))

    t = threading.Thread(target=worker)
    t.start()
    t.join()
    assert errors == [-2147417842]  # RPC_E_WRONG_THREAD
    assert forwarded_ok == [Size(4.0, 6.0)]

    # Explicit disconnect -> RO_E_CLOSED
    owner = panel._dynwinrt_composition_owner
    owner.disconnect()
    assert owner.is_closed
    with pytest.raises(OSError) as exc_info:
        panel.trigger_apply_template()
    assert exc_info.value.winerror == -2147483629  # RO_E_CLOSED
    release_projected(panel)
    assert fixture.inner_drops == 1

    # Reject async def callback in DynWinRTOverrideInterface.from_plan
    overrides_plan = _register_fixture_interfaces()[6]

    async def bad_async(_slot, _args):
        return []

    with pytest.raises(TypeError, match="synchronous"):
        DynWinRTOverrideInterface.from_plan(overrides_plan, [8], bad_async)

    # Legacy DynWinRTOverrideInterface shim still executes cleanly on generalized DynamicOuter!
    iid_overrides = _TestComposablePanelFixture.iid_overrides()
    factory_reg = _register_fixture_interfaces()[3]
    panel_reg = _register_fixture_interfaces()[4]
    legacy_calls = []
    legacy_ovr = DynWinRTOverrideInterface(
        iid_overrides,
        ["size_f32_to_size_f32", "size_f32_to_size_f32", "void0"],
        {
            6: lambda sz: (sz[0] * 3.0, sz[1] * 4.0),
            8: lambda: legacy_calls.append(True),
        },
    )
    factory = fixture.factory()
    composed = factory_reg.method(6).invoke_composed_with_overrides(
        factory, [], 0, 0, 1, True, [legacy_ovr]
    )
    factory.release()
    measured = _unpack_size(
        panel_reg.method(7).invoke(composed, [_pack_size(Size(5.0, 6.0))])
    )
    assert measured == Size(15.0, 24.0)
    panel_reg.method(9).invoke(composed, [])
    assert legacy_calls == [True]
    composed.release()
    assert fixture.inner_drops == 2


def test_unraisable_override_exception_propagates_hresult_and_diagnostic():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)

    class FailingPanel(Panel):
        def measure_override(self, available_size: Size) -> Size:
            raise ValueError("boom in measure_override")

    unraisable = []
    prev_hook = sys.unraisablehook
    sys.unraisablehook = unraisable.append
    try:
        panel = FailingPanel("fail")
        with pytest.raises(OSError):
            panel.trigger_measure(Size(10.0, 10.0))
        diag = panel._dynwinrt_composition_owner.take_error()
        assert diag is not None and "MeasureOverride" in diag
        release_projected(panel)
    finally:
        sys.unraisablehook = prev_hook

    assert len(unraisable) == 1
    assert isinstance(unraisable[0].exc_value, ValueError)
    assert "boom in measure_override" in str(unraisable[0].exc_value)
    assert fixture.inner_drops == 1


def test_cast_base_rejects_identity_and_marshaling_iids():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)

    class ProbePanel(Panel):
        def measure_override(self, available_size: Size) -> Size:
            return super().measure_override(available_size)

    forbidden_iids = [
        "00000000-0000-0000-0000-000000000000",  # zero GUID
        "00000000-0000-0000-C000-000000000046",  # IUnknown
        "AF86E2E0-B12D-4C6A-9C5A-D7AA65101E90",  # IInspectable
        "00000038-0000-0000-C000-000000000046",  # IWeakReferenceSource
        "94EA2B94-E9CC-49E0-C0FF-EE64CA8F5B90",  # IAgileObject
        "00000003-0000-0000-C000-000000000046",  # IMarshal
    ]
    with projected_lifetime_scope():
        panel = ProbePanel("cast-base-guard")
        for guid_str in forbidden_iids:
            with pytest.raises(OSError) as exc_info:
                panel._obj.cast_base(WinGUID.parse(guid_str))
            assert exc_info.value.winerror == -2147024809  # E_INVALIDARG
    assert fixture.inner_drops == 1


def test_python_dynwinrt_value_alias_keeps_overrides_live_until_alias_drops():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)
    panel_reg = _register_fixture_interfaces()[4]

    class AliasPanel(Panel):
        def __init__(self, tag: str) -> None:
            super().__init__(tag)
            self.calls = 0

        def measure_override(self, available_size: Size) -> Size:
            self.calls += 1
            base = super().measure_override(available_size)
            return Size(base.width + 7.0, base.height + 8.0)

    for iteration in range(3):
        p = AliasPanel(f"alias-{iteration}")
        p_ref = weakref.ref(p)
        # External Python alias to the EXACT SAME DynWinRTValue (`p._obj`)!
        alias = p._obj
        del p
        gc.collect()

        # Alias must keep wrapper + overrides live (no premature disconnect, no crash!)
        assert p_ref() is not None
        assert fixture.inner_drops == iteration
        assert not alias.is_null()
        res = _unpack_size(
            panel_reg.method(7).invoke(alias, [_pack_size(Size(10.0, 20.0))])
        )
        assert res == Size(12.0, 18.0)
        assert p_ref().calls == 1

        # Once the external alias drops, cyclic GC cleans up wrapper + native inner cleanly.
        del alias
        gc.collect()
        assert p_ref() is None
        assert fixture.inner_drops == iteration + 1


def test_dual_handle_wrapper_gc_and_aliases_on_either_handle():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)
    iid_panel = _TestComposablePanelFixture.iid_panel()
    panel_reg = _register_fixture_interfaces()[4]

    class DualHandlePanel(Panel):
        def __init__(self, tag: str) -> None:
            super().__init__(tag)
            # Simulate a non-default collection view (`_collection_obj`) on the same wrapper.
            self._collection_obj = self._obj.cast(iid_panel)
            self._collection_obj._attach_composition_gc(self._dynwinrt_composition_owner)
            self.calls = 0

        def measure_override(self, available_size: Size) -> Size:
            self.calls += 1
            base = super().measure_override(available_size)
            return Size(base.width + 3.0, base.height + 4.0)

    # (a) Dual internal handles with zero external aliases collect cleanly!
    p = DualHandlePanel("dual-clean")
    p_ref = weakref.ref(p)
    del p
    gc.collect()
    assert p_ref() is None
    assert fixture.inner_drops == 1

    # (b) External alias on `_obj` keeps wrapper + callbacks alive until alias drops!
    p = DualHandlePanel("dual-alias-obj")
    p_ref = weakref.ref(p)
    alias_obj = p._obj
    del p
    gc.collect()
    assert p_ref() is not None
    assert fixture.inner_drops == 1
    assert _unpack_size(
        panel_reg.method(7).invoke(alias_obj, [_pack_size(Size(10.0, 20.0))])
    ) == Size(8.0, 14.0)
    assert p_ref().calls == 1
    del alias_obj
    gc.collect()
    assert p_ref() is None
    assert fixture.inner_drops == 2

    # (c) External alias on `_collection_obj` keeps wrapper + callbacks alive until alias drops!
    p = DualHandlePanel("dual-alias-col")
    p_ref = weakref.ref(p)
    alias_col = p._collection_obj
    del p
    gc.collect()
    assert p_ref() is not None
    assert fixture.inner_drops == 2
    assert _unpack_size(
        panel_reg.method(7).invoke(alias_col, [_pack_size(Size(10.0, 20.0))])
    ) == Size(8.0, 14.0)
    assert p_ref().calls == 1
    del alias_col
    gc.collect()
    assert p_ref() is None
    assert fixture.inner_drops == 3

    # (d) External alias on `_dynwinrt_composition_owner` keeps wrapper alive until alias drops!
    p = DualHandlePanel("dual-alias-owner")
    p_ref = weakref.ref(p)
    alias_owner = p._dynwinrt_composition_owner
    del p
    gc.collect()
    assert p_ref() is not None
    assert alias_owner.is_alive
    del alias_owner
    gc.collect()
    assert p_ref() is None
    assert fixture.inner_drops == 4

    # (e) Transferring composition GC into a released or non-Object value is a safe no-op
    #     that must not steal the link or drift live_count.
    p = DualHandlePanel("transfer-guard")
    p_ref = weakref.ref(p)
    scalar = DynWinRTValue.from_i32(42)
    scalar._transfer_composition_gc(p._obj)
    released = p._obj.cast(iid_panel)
    released.release()
    released._transfer_composition_gc(p._obj)
    del scalar, released, p
    gc.collect()
    assert p_ref() is None
    assert fixture.inner_drops == 5


def test_private_bind_slot_ignores_global_iid_registration_order():
    fixture = _TestComposablePanelFixture(protected_only=True)
    Panel = _make_panel_base_class(fixture, protected_only=True)
    iid_overrides = _TestComposablePanelFixture.iid_overrides()

    # Invalid slot (< 6) fails closed with ValueError.
    with pytest.raises(ValueError):
        DynWinRTMethodSig()._bind_slot(5)

    # Bind slot 18 privately with exact WinMD order:
    # [out] i32, [out_fill] i32[], [in] i32 -> [out] bool
    # even though IID_PANEL_OVERRIDES is already registered in global MetadataTable!
    i32_arr = DynWinRTType.array_type(DynWinRTType.i32_type())
    private_fill = (
        DynWinRTMethodSig()
        .add_out(DynWinRTType.i32_type())
        .add_out_fill(i32_arr)
        .add_in(DynWinRTType.i32_type())
        .add_out(DynWinRTType.bool_type())
        ._bind_slot(18)
    )

    class Sub(Panel):
        def __init__(self) -> None:
            super().__init__()

    with projected_lifetime_scope():
        p = Sub()
        base = p._obj.cast_base(iid_overrides)
        try:
            buf = DynWinRTArray.from_object_values(
                [DynWinRTValue.from_i32(0) for _ in range(3)],
                DynWinRTType.i32_type(),
            ).to_value()
            res = private_fill.invoke_all(base, [buf, DynWinRTValue.from_i32(7)])
        finally:
            base.release()
        assert res[0].to_number() == 3
        assert [v.to_number() for v in res[1].as_array().to_values()] == [0, 7, 14]
        assert res[2].to_bool() is True
    assert fixture.inner_drops == 1

