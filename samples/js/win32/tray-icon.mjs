// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { parseArgs } from "node:util";
import { TrayIcon } from "./tray-icon-helper.mjs";

const { icon, seconds } = parseOptions();
const tray = new TrayIcon({
  icon,
  tooltip: "dynwinrt JavaScript tray sample",
  onClick: () => console.log("Tray icon clicked."),
  menu: [
    { label: "Update tooltip", onClick: () => tray.setTooltip(`Updated at ${new Date().toISOString()}`) },
    { label: "Exit", onClick: () => tray.close() },
  ],
});

const stop = () => tray.close();
const timer = setTimeout(stop, seconds * 1000);
process.on("SIGINT", stop);
try {
  await tray.show();
} finally {
  clearTimeout(timer);
  process.off("SIGINT", stop);
}

function parseOptions() {
  const { values } = parseArgs({
    options: {
      seconds: { type: "string" },
      icon: { type: "string" },
    },
  });
  const seconds = values.seconds ?? "10";
  const maxSeconds = 2147483; // Node timers use signed 32-bit milliseconds.
  if (!/^\d+$/.test(seconds) || Number(seconds) > maxSeconds) {
    throw new RangeError(`--seconds must be an integer from 0 to ${maxSeconds}`);
  }
  return { icon: values.icon, seconds: Number(seconds) };
}
