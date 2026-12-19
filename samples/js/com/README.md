# Classic COM samples for Node.js

These examples run on Windows 10 or 11 without opening dialogs, launching
shortcuts or changing settings. Use Node.js 24 or later for `using` and
`DisposableStack`, and PowerShell 7 for the setup commands.

## Generate and run

Use `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`
`71.0.14-preview`. The script looks in the local NuGet cache. For another
location, set `DYNWINRT_WIN32_WINMD` or pass `-Win32Winmd` with the file path.
With the repository's Rust build prerequisites installed, start at the repo root:

```powershell
cargo build -p dynwinrt-codegen
npm --prefix bindings/js install
npm --prefix bindings/js run build:debug
cd samples\js\com
npm install
.\generate.ps1 -Codegen ..\..\..\target\debug\dynwinrt-codegen.exe
npm run uia
npm run wmi
npm run shell
```

If `dynwinrt-codegen` is on `PATH`, omit `-Codegen`. The sample package
links to the local `bindings/js` build. Generated files stay in `generated/`.

| Command | What to expect |
| --- | --- |
| [npm run uia](uia-inspector.mjs) | The desktop and up to five child elements, with names, class names, process IDs and window handles. Window titles may contain private information. |
| [npm run wmi](wmi-system-info.mjs) | Two local `ROOT\CIMV2` query results: Windows caption and build, then the first processor's name and core count. Requires access to the Windows Management Instrumentation service. |
| [npm run shell](shell-shortcut.mjs) | A temporary `.lnk` pointing to Node.js. A fresh `ShellLink` checks the path, description and `System.AppUserModel.ID` before the temporary directory is removed. |

## Where the ABI matters

`CUIAutomation` is activated by CLSID because it has no generated default
interface. The inspector uses `IUIAutomationUnsafe` for the factory calls
and the safe `IUIAutomationElement` projection for the properties.
[com-helpers.mjs](com-helpers.mjs) adopts each transferred interface once.
It also supplies native NULL credentials for `ConnectServer`, sets impersonation
only on the local services proxy, and gives `Next` space for exactly one row.
`GetObjectText` returns a BSTR that the runtime copies and frees. All COM
references are released before the apartment closes.

See also the [Python versions](../../python/com/README.md).
