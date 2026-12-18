# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Show a notification area icon with a right-click menu."""

import argparse
import asyncio
from datetime import datetime, timezone

from tray_icon_helper import MenuItem, TrayIcon


async def run(seconds: int, icon: str | None) -> None:
    def update_tooltip() -> None:
        tray.set_tooltip(f"Updated at {datetime.now(timezone.utc).isoformat()}")

    tray = TrayIcon(
        "dynwinrt Python tray sample",
        icon=icon,
        on_click=lambda x, y: print("Tray icon clicked."),
        menu=[
            MenuItem("Update tooltip", update_tooltip),
            MenuItem("Exit", lambda: tray.close()),
        ],
    )
    timer = asyncio.get_running_loop().call_later(seconds, tray.close)
    try:
        await tray.show()
    finally:
        timer.cancel()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=10, help="Display time (0 for a smoke check)")
    parser.add_argument("--icon", help="Path to a private .ico file")
    args = parser.parse_args()
    if args.seconds < 0:
        parser.error("--seconds must be non-negative")
    try:
        asyncio.run(run(args.seconds, args.icon))
    except KeyboardInterrupt:
        pass
