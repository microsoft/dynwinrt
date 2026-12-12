// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verify that generated `.d.ts` files are valid TypeScript declarations by
//! running `tsc --noEmit --strict` against them. This catches declaration-level
//! bugs like missing imports, invalid syntax, or type reference errors that
//! would break IntelliSense and type-checking for consumers.

use std::fs;
use std::process::Command;

use crate::support;

#[test]
fn generated_dts_passes_tsc_no_emit() {
    let Some(windows_winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");
    let tmp = support::TempDir::new("tsc-check");

    // Generate Uri (covers class, interface, struct, enum)
    let status = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--lang",
            "js",
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .status()
        .expect("spawn dynwinrt-codegen");
    assert!(status.success(), "codegen failed (Uri): {:?}", status);

    // Generate StorageFile (covers async methods, delegate params, required interfaces)
    let status2 = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.Storage",
            "--class-name",
            "StorageFile",
            "--lang",
            "js",
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .status()
        .expect("spawn dynwinrt-codegen");
    assert!(
        status2.success(),
        "codegen failed (StorageFile): {:?}",
        status2
    );

    // Generate User to cover a system-returned class with no public constructor.
    let status3 = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.System",
            "--class-name",
            "User",
            "--lang",
            "js",
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .status()
        .expect("spawn dynwinrt-codegen");
    assert!(status3.success(), "codegen failed (User): {:?}", status3);

    let status4 = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.ApplicationModel.Contacts",
            "--class-name",
            "ContactDate",
            "--lang",
            "js",
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .status()
        .expect("spawn dynwinrt-codegen");
    assert!(
        status4.success(),
        "codegen failed (ContactDate): {:?}",
        status4
    );

    // Generate HttpClient (implements IClosable + WithProgress async operations)
    let status5 = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.Web.Http",
            "--class-name",
            "HttpClient",
            "--lang",
            "js",
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .status()
        .expect("spawn dynwinrt-codegen");
    assert!(
        status5.success(),
        "codegen failed (HttpClient): {:?}",
        status5
    );

    fs::write(
        tmp.path().join("constructor-usage.ts"),
        r#"import { Uri } from "./windows/foundation/Uri.js";
import { User } from "./windows/system/User.js";
import { ContactDate } from "./windows/application-model/contacts/ContactDate.js";
import { IReference_UInt32 } from "./windows/foundation/IReference_UInt32.js";
import { IStringable } from "./windows/foundation/IStringable.js";
import { releaseProjected } from "./lifetime.js";

new Uri("https://example.com");
new Uri("https://example.com/base/", "child");
// @ts-expect-error Uri has no zero-argument activation.
new Uri();
// @ts-expect-error User instances can only be returned by the system.
new User();

const owner = IStringable.implement({ toString: () => "public view" });
const view: IStringable = IStringable.fromImplementation(owner);
function consumeStringable(value: IStringable): string { return value.toString(); }
const text: string = consumeStringable(view);
void text;
// @ts-expect-error Native interface constructors remain internal.
new IStringable(owner.toValue());
releaseProjected(view);
owner.dispose();

const contactDate = ContactDate.create();
const day: number | null = contactDate.day;
void day;
// @ts-expect-error Nullable UInt32 getters require a null guard under strictNullChecks.
const nonNullableDay: number = contactDate.day;
void nonNullableDay;
contactDate.day = 17;
contactDate.day = null;
declare const legacyDay: IReference_UInt32;
contactDate.day = legacyDay;
// @ts-expect-error Nullable UInt32 properties do not accept strings.
contactDate.day = "17";
"#,
    )
    .expect("write constructor usage");

    support::write_winrt_runtime_stub(tmp.path());
    support::run_strict_tsc(&tsc, tmp.path());

    // Also verify `using` / `await using` with `ProjectedLifetimeScope`, `IClosable`,
    // flattened standalone `IClosable` interfaces (`IRandomAccessStream`),
    // closable classes (`HttpClient`), and `enterRoApartment` when ESNext.Disposable is enabled.
    fs::write(
        tmp.path().join("using-scope.ts"),
        r#"import { DynWinRtValue, enterRoApartment, RO_INIT_MULTITHREADED } from "@microsoft/dynwinrt";
import { createProjectedLifetimeScope } from "./lifetime.js";
import { IClosable } from "./windows/foundation/IClosable.js";
import { Uri } from "./windows/foundation/Uri.js";
import { IRandomAccessStream } from "./windows/storage/streams/IRandomAccessStream.js";
import { HttpClient } from "./windows/web/http/HttpClient.js";

async function checkUsing(raw: DynWinRtValue) {
    using apartment = enterRoApartment(RO_INIT_MULTITHREADED);
    const _aptDisposed: boolean = apartment.disposed;
    using scope = createProjectedLifetimeScope();
    const _disposed: boolean = scope.disposed;
    await using asyncScope = createProjectedLifetimeScope();
    void asyncScope.disposeAsync(1000);
    using client = new HttpClient();
    client.close();
    const op = client.getStringAsync(new Uri("https://example.com"));
    op.cancel();
    op.cancel({ force: true });
    using closable = IClosable.from(raw);
    closable.close();
    using stream = IRandomAccessStream.from(raw);
    stream.close();
    // @ts-expect-error Native IClosable constructor remains private.
    new IClosable();
    // @ts-expect-error Uri does not implement IClosable and cannot be used with `using`.
    using notClosable = new Uri("https://example.com");
    void [_aptDisposed, _disposed, notClosable];
}
void checkUsing;
"#,
    )
    .expect("write using-scope.ts");
    let esnext_tsconfig = tmp.path().join("tsconfig.esnext.json");
    fs::write(
        &esnext_tsconfig,
        r#"{
  "compilerOptions": {
    "target": "ESNext",
    "lib": ["ESNext", "ESNext.Disposable", "DOM"],
    "module": "Node16",
    "moduleResolution": "Node16",
    "strict": true,
    "noEmit": true,
    "skipLibCheck": false,
    "types": []
  },
  "include": ["globals.d.ts", "lifetime.d.ts", "windows/**/*.d.ts", "using-scope.ts"]
}"#,
    )
    .expect("write esnext tsconfig");
    let esnext_output = support::tsc_command(&tsc)
        .args(["--noEmit", "-p"])
        .arg(&esnext_tsconfig)
        .current_dir(tmp.path())
        .output()
        .expect("spawn esnext tsc");
    assert!(
        esnext_output.status.success(),
        "tsc --noEmit (ESNext + using) failed on lifetime.d.ts!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&esnext_output.stdout),
        String::from_utf8_lossy(&esnext_output.stderr)
    );
}

#[test]
fn strict_tsc_helper_catches_unimported_subdirectory_dts_and_stub_escapes() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let tmp = support::TempDir::new("tsc-strict-guard");
    support::write_winrt_runtime_stub(tmp.path());
    let sub = tmp.path().join("windows").join("sample");
    fs::create_dir_all(&sub).expect("create sample subdir");
    // Unimported subdirectory declaration with an unresolved type reference.
    fs::write(
        sub.join("Broken.d.ts"),
        "export declare function broken(arg: MissingImportedType): void;\n",
    )
    .expect("write broken subdir dts");
    fs::write(
        tmp.path().join("consumer.ts"),
        r#"import { DynWinRtValue } from "@microsoft/dynwinrt";
declare const value: DynWinRtValue;
// Must fail because the runtime stub has no `[key: string]: any` escape hatch.
value.nonExistentRuntimeMethod();
// Must fail under `strict: true` (`strictNullChecks`).
const required: string = null;
void required;
"#,
    )
    .expect("write guard consumer");

    let output =
        support::run_strict_tsc_output(&tsc, tmp.path(), &support::StrictTscOptions::default());
    let diagnostics = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "expected strict tsc helper to reject broken subdirectory .d.ts and stub escape hatches"
    );
    assert!(
        diagnostics.contains("MissingImportedType"),
        "expected unimported subdirectory .d.ts error, got:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("nonExistentRuntimeMethod"),
        "expected strict runtime stub to reject unknown member access, got:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("TS2322"),
        "expected strictNullChecks error (TS2322), got:\n{diagnostics}"
    );
}

#[test]
fn real_xaml_hierarchy_flat_class_subtyping_and_composable_subclassing_pass_strict_tsc() {
    let Some(windows_winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");
    let tmp = support::TempDir::new("tsc-xaml-hierarchy");
    let classes = [
        "Windows.UI.Xaml.DependencyObject",
        "Windows.UI.Xaml.UIElement",
        "Windows.UI.Xaml.FrameworkElement",
        "Windows.UI.Xaml.Controls.TextBlock",
        "Windows.UI.Xaml.Controls.Button",
        "Windows.UI.Xaml.Controls.Panel",
        "Windows.UI.Xaml.Controls.StackPanel",
        "Windows.UI.Xaml.Media.Brush",
        "Windows.UI.Xaml.Media.SolidColorBrush",
        "Windows.UI.Xaml.Automation.AutomationProperties",
    ]
    .join(",");

    let output = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--class-name",
            &classes,
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .output()
        .expect("spawn dynwinrt-codegen");
    assert!(
        output.status.success(),
        "codegen failed for Windows.UI.Xaml hierarchy:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    fs::write(
        tmp.path().join("xaml-hierarchy-consumer.ts"),
        r#"import {
  AutomationProperties,
  Brush,
  Button,
  DependencyObject,
  FrameworkElement,
  Panel,
  SolidColorBrush,
  StackPanel,
  TextBlock,
  UIElement,
} from './index.js';
import { disposeComposition } from './lifetime.js';

const tb = new TextBlock();
const btn = new Button();
const brush = new SolidColorBrush();
const sp = new StackPanel();

// Sealed & composable subclasses passed to composable base APIs
AutomationProperties.setName(tb, 'Hello');
AutomationProperties.setName(btn, 'Click');
AutomationProperties.setName(sp, 'Stack');
AutomationProperties.setName(brush, 'Brush');

tb.foreground = brush;
btn.foreground = brush;
btn.background = brush;
sp.children.append(tb);
sp.children.append(btn);

const asBrush: Brush = brush;
const asFe1: FrameworkElement = tb;
const asFe2: FrameworkElement = btn;
const asFe3: FrameworkElement = sp;
const asUi1: UIElement = tb;
const asUi2: UIElement = btn;
const asDep1: DependencyObject = tb;
const asDep2: DependencyObject = btn;
const asDep3: DependencyObject = brush;
const asDep4: DependencyObject = asUi1;
void [asBrush, asFe1, asFe2, asFe3, asUi1, asUi2, asDep1, asDep2, asDep3, asDep4];

class CustomPanel extends Panel {
  constructor() {
    super();
  }

  protected override measureOverride(availableSize: { width: number; height: number }): { width: number; height: number } {
    return super.measureOverride(availableSize);
  }
}

const custom = new CustomPanel();
sp.children.append(custom);
AutomationProperties.setName(custom, 'Custom');
disposeComposition(custom);
custom.dispose();

{
  using _uBtn = new Button();
  using _uBtnFactory = Button.createInstance(null);
  using _uPanel = new CustomPanel();
  void [_uBtn, _uBtnFactory, _uPanel];
}
Button.createInstance(null).dispose();

// @ts-expect-error Protected composable constructor cannot be called directly.
new DependencyObject();
// @ts-expect-error Protected composable constructor cannot be called directly.
new FrameworkElement();
// @ts-expect-error Protected composable constructor cannot be called directly.
new Brush();
// @ts-expect-error Sealed non-IClosable TextBlock cannot be used with `using`.
{ using _badTb = new TextBlock(); void _badTb; }
// @ts-expect-error Sealed non-IClosable SolidColorBrush cannot be used with `using`.
{ using _badBrush = new SolidColorBrush(); void _badBrush; }
// @ts-expect-error Overridable method is not callable on public FrameworkElement type.
asFe2.measureOverride({ width: 1, height: 2 });
"#,
    )
    .expect("write xaml-hierarchy-consumer.ts");

    support::write_winrt_runtime_stub(tmp.path());
    let tsconfig = tmp.path().join("tsconfig.xaml.json");
    fs::write(
        &tsconfig,
        r#"{
  "compilerOptions": {
    "target": "ESNext",
    "lib": ["ESNext", "ESNext.Disposable", "DOM"],
    "module": "Node16",
    "moduleResolution": "Node16",
    "strict": true,
    "noImplicitOverride": true,
    "noEmit": true,
    "skipLibCheck": false,
    "types": []
  },
  "include": ["globals.d.ts", "lifetime.d.ts", "index.d.ts", "windows/**/*.d.ts", "xaml-hierarchy-consumer.ts"]
}"#,
    )
    .expect("write xaml tsconfig");
    let tsc_out = support::tsc_command(&tsc)
        .args(["--noEmit", "-p"])
        .arg(&tsconfig)
        .current_dir(tmp.path())
        .output()
        .expect("spawn tsc");
    assert!(
        tsc_out.status.success(),
        "strict tsc failed on real Windows.UI.Xaml hierarchy!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&tsc_out.stdout),
        String::from_utf8_lossy(&tsc_out.stderr)
    );
}

#[test]
fn two_pass_incremental_cross_namespace_collision_passes_strict_tsc() {
    let Some(windows_winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");
    let tmp = support::TempDir::new("tsc-multipass-collision");

    // Pass 1: Windows.UI.Composition.CompositionTarget (no collision yet)
    let pass1 = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--namespace",
            "Windows.UI.Composition",
            "--class-name",
            "CompositionTarget",
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .output()
        .expect("spawn dynwinrt-codegen pass 1");
    assert!(
        pass1.status.success(),
        "Pass 1 codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&pass1.stdout),
        String::from_utf8_lossy(&pass1.stderr)
    );

    // Pass 2: Windows.UI.Xaml.Media.CompositionTarget into the SAME --output directory
    let pass2 = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--namespace",
            "Windows.UI.Xaml.Media",
            "--class-name",
            "CompositionTarget",
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .output()
        .expect("spawn dynwinrt-codegen pass 2");
    assert!(
        pass2.status.success(),
        "Pass 2 incremental collision codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&pass2.stdout),
        String::from_utf8_lossy(&pass2.stderr)
    );

    let index_dts = fs::read_to_string(tmp.path().join("index.d.ts")).expect("read index.d.ts");
    assert!(
        index_dts.contains(
            "export { UICompositionCompositionTarget } from './windows/ui/composition/CompositionTarget.js';"
        ),
        "index.d.ts missing retained colliding export:\n{index_dts}"
    );
    assert!(
        index_dts.contains(
            "export { UIXamlMediaCompositionTarget } from './windows/ui/xaml/media/CompositionTarget.js';"
        ),
        "index.d.ts missing new colliding export:\n{index_dts}"
    );
    assert!(
        !index_dts.contains("export { CompositionTarget }"),
        "index.d.ts must not export ambiguous short name:\n{index_dts}"
    );
    assert!(
        !index_dts.contains("Composable"),
        "index.d.ts must not leak internal composable helper identifiers:\n{index_dts}"
    );

    fs::write(
        tmp.path().join("multipass-consumer.ts"),
        r#"import {
  UICompositionCompositionTarget,
  UIXamlMediaCompositionTarget,
} from './index.js';
import {
  CompositionTarget as CompSubpathTarget,
  UICompositionCompositionTarget as CompSubpathQualified,
} from './windows/ui/composition/CompositionTarget.js';
import {
  CompositionTarget as XamlSubpathTarget,
  UIXamlMediaCompositionTarget as XamlSubpathQualified,
} from './windows/ui/xaml/media/CompositionTarget.js';

declare const compTarget: UICompositionCompositionTarget;
const sameComp1: CompSubpathTarget = compTarget;
const sameComp2: CompSubpathQualified = sameComp1;
const _comment: string = sameComp2.comment;

const xamlOnRendered: typeof UIXamlMediaCompositionTarget.onRendered = XamlSubpathTarget.onRendered;
const xamlOnRendering: typeof XamlSubpathQualified.onRendering = UIXamlMediaCompositionTarget.onRendering;
void [_comment, xamlOnRendered, xamlOnRendering];
"#,
    )
    .expect("write multipass-consumer.ts");

    support::write_winrt_runtime_stub(tmp.path());
    support::run_strict_tsc(&tsc, tmp.path());
}
