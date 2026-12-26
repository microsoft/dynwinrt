# Classic COM samples for Python

These examples run on Windows 10 or 11 without opening dialogs, launching
shortcuts or changing settings. Use CPython 3.11 or later and PowerShell 7.

## Generate and run

Use `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`
`71.0.14-preview`. The script looks in the local NuGet cache. For another
location, set `DYNWINRT_WIN32_WINMD` or pass `-Win32Winmd` with the file path.
With the repository's Rust build prerequisites installed, start at the repo root:

```powershell
cargo build -p dynwinrt-codegen
python -m venv bindings\py\.venv
$python = (Resolve-Path .\bindings\py\.venv\Scripts\python.exe).Path
& $python -m pip install maturin
& $python -m maturin build -m bindings\py\Cargo.toml -i $python
& $python -m pip install (Get-ChildItem .\target\wheels\dynwinrt-*.whl | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
cd samples\python\com
.\generate.ps1 -Codegen ..\..\..\target\debug\dynwinrt-codegen.exe
.\run.ps1 $python -Sample uia
.\run.ps1 $python -Sample wmi
.\run.ps1 $python -Sample shell
```

If `dynwinrt-codegen` is on `PATH`, omit `-Codegen`. `run.ps1` installs
the wheel from `generated\dist` into the selected environment. Use a dedicated
environment because other samples can also install a package named `generated`.
The interpreter can be supplied first or with `-Python`; it defaults to `python`.

| Sample | What to expect |
| --- | --- |
| [uia](uia_inspector.py) | The desktop runtime ID, available bounds and up to five child controls, with names, class names, process IDs and window handles. Window titles may contain private information. |
| [wmi](wmi_system_info.py) | Two local `ROOT\CIMV2` query results: Windows caption and version, then the first processor's name and core count. Requires access to the Windows Management Instrumentation service. |
| [shell](shell_shortcut.py) | A temporary `.lnk` pointing to Python. A fresh `ShellLink` checks the path, description and `System.AppUserModel.ID` before the temporary directory is removed. |

## Where the ABI matters

`CUIAutomation` is activated by CLSID because it has no generated default
interface. `project_as` gives the inspector a safe generated `IUIAutomation`.
The inspector converts desktop SAFEARRAYs into integers and `RECT` objects,
and reads the conditions of an `IUIAutomationAndCondition` filter.
`ExitStack` releases each returned rectangle and condition wrapper.

The WMI sample uses generated interfaces throughout. It passes `None` credentials
to `connect_server` and calls `set_proxy_impersonation` only on the trusted local
services proxy. `row.get` and `row.next` return owned variants; `with` releases
each one. `(0x40005,)` ends property enumeration without a value.

See also the [JavaScript versions](../../js/com/README.md).
