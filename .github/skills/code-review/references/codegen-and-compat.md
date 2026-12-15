# Codegen and consumer compatibility

## Which consumer changes behavior?

Build the reviewed generator and affected runtime from the exact revisions.
Use an isolated checkout for read-only reviews and clean it up afterwards.
Generate into separate directories with the same metadata, selectors, target,
package name and options. Choose a real Windows SDK, Win32 or WinAppSDK API
that reaches the change. Use a minimal fixture if the SDK lacks the specific
shape. Inspect the actual output, not just renderer strings.

Pick the comparisons that isolate the changed contract:

| Question | Compare |
| --- | --- |
| What did the patch change? | Base vs head with the same consumer and inputs. Change only the generator or runtime where possible. |
| Must existing clients regenerate? | Previously shipped output on its supported runtime vs the new runtime, **without** regenerating the client. |
| Does regeneration break source or behavior? | The same consumer against released and freshly generated bindings; typecheck and run it. |
| Does new output require a new runtime feature? | Check the declared version range and capability guard. Test the oldest supported pairing or the promised early rejection of an incompatible runtime. |

Check manifests, package layout, exports, helpers, declarations and snapshots.
Exercise lazy exports, not just the package import. Verify clean and incremental
generation where supported; incompatible producer versions must not partially
overwrite output. Name the released contract and affected caller before asking
for a shim. For intentional breaks, verify the rationale and migration path.

## Do dispatch, conversion and declarations agree?

- Follow metadata through projection/IR to the wrapper, native signature and
  return conversion. Renderers must not infer ABI contracts. Check class and
  interface projections, constructors, instance/static calls, paired and
  standalone setters, event adapters and nested collection helpers as relevant.
- For overloads, observe **which native slot ran and which values arrived**.
  Compare the dispatcher with a direct alias or single candidate. Add/remove
  a competing overload, reverse declaration order and vary a trailing
  argument. Exact matches must precede permissive QI and fallback; propagate
  failures other than a genuine non-match. Check positional and keyword calls.
- Compare the guard with the converter's actual input domain. A Python
  `memoryview` can also be a `Sequence`; inspect format, item size, dimension
  and strides before assuming a byte buffer. Contrast a byte slice, a wider
  numeric view and a typed `DynWinRTArray`. Check JS `Buffer`/typed arrays,
  `bigint` vs safe integers, enums and Python `bool` vs `__index__`. Reject
  non-finite, fractional or out-of-range integer inputs before conversion.
- Typecheck the **same overload group** you exercised. Look for overlapping
  or unreachable overloads, missing imports, double unwrapping and differences
  between runtime, `.pyi`, `--no-pyi` and `.d.ts` surfaces. Preserve required
  nominal brands, contextual callback types, nullability and argument counts.
  Verify negative cases fail for the intended argument, not a broken import.

## Does the projection preserve native meaning?

- WinRT generic IIDs must distinguish `Char16` (`c2`) from `UInt16` (`u2`)
  even where storage is shared. Preserve interleaved input, output and fill
  parameter order in both forward and reverse calls. Check delegate and event
  adapters enforce the same signature and synchronous-handler rules.
- Distinguish `IReference<T>` values and nulls from `Object` boxing. Do not
  guess ambiguous types. Check concrete runtime-class projection, boxed
  `IPropertyValue`, ungenerated classes and raw-return mode separately.
  Reject Classic COM-only carriers at every WinRT entrypoint.
- Distinguish a borrowed input, a fresh copy, a live view and an immutable
  snapshot. Check identity, mutate the source and try the mutable interface
  when exclusion is promised. QI selects an interface; it does not create a
  snapshot. Verify key count and lookup by the original native key, not just
  equality after two potentially lossy conversions. Check `null` vs zero,
  freshly boxed equal keys and distinct UTF-16 code units where relevant.
- Keep collection producer `ElementPlan` limits distinct from what Windows
  can return. For COM and flat Win32, match the exact declared carrier and
  API tier. Safe generated modules must not import unsafe companions; check
  runtime files **and** declarations. Require explicit, fingerprinted
  contracts where metadata lacks direction, ownership or cleanup evidence.
  Adding a handle type must not implicitly enable unaudited pointer methods.

## Inspect the deliverable

Follow the [repository declaration checks](../../../copilot-instructions.md#declaration-type-checking)
for changed declarations and runtime typing. Use the shared
[TS](../../../../tools/dynwinrt-codegen/tests/support/mod.rs) and
[Python](../../../../tools/dynwinrt-codegen/tests/common/mod.rs) test helpers.
Set the relevant `DYNWINRT_REQUIRE_TSC`, `DYNWINRT_REQUIRE_MYPY` and
`DYNWINRT_REQUIRE_PYRIGHT` flags to `1` and [verify execution](ci-packaging-tests.md).

- **JS/TS:** Scan generated JS for residual `__DWRT_REF__` markers, parse it
  and load the affected modules. Check circular imports, lazy registration
  and exports. For module-mode changes, bundle and run the opt-in output
  and compare default CommonJS output with the base. Run
  `tsc --noEmit --strict` with `skipLibCheck: false`, positive consumers and
  `@ts-expect-error` cases. For newly exposed helper types, also run
  `tsc --declaration` with inferred exports and name collisions.
- **Python:** Parse generated sources and import the selected types against
  the built wheel. Run `mypy --strict` and strict Pyright on generated stubs
  and positive/negative consumers. For staged stubs use `--no-site-packages`
  with the intended `dynwinrt/__init__.pyi`; check unused ignores. Verify
  recursive runtime parity with `python bindings\py\tests\run_stubtest.py dynwinrt --allowlist bindings\py\stubtest_allowlist.txt --ignore-disjoint-bases`.
