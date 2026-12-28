// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DynWin32, DynWin32Function } from "../../bindings/js/dist/win32-unsafe.js";
import { resolveCodegenInvocation } from "./codegen.mjs";

function measure(name, call, check) {
  const samples = [];
  for (let round = 0; round < 5; round++) {
    for (let i = 0; i < 500; i++) call();
    assert.ok(check(call()), name);
    const start = process.hrtime.bigint();
    for (let i = 0; i < 10000; i++) call();
    samples.push(Number(process.hrtime.bigint() - start) / 10000);
  }
  console.log(`${name}: ${samples.sort((a, b) => a - b)[2].toFixed(1)} ns`);
}

const winmd = process.env.DYNWINRT_WIN32_WINMD;
assert.ok(winmd, "Set DYNWINRT_WIN32_WINMD to Windows.Win32.winmd");
const dir = mkdtempSync(join(tmpdir(), "dynwinrt-pid-"));
try {
  const output = join(dir, "generated");
  const scope = join(dir, "node_modules", "@microsoft");
  mkdirSync(scope, { recursive: true });
  symlinkSync(resolve("bindings/js"), join(scope, "dynwinrt"), "junction");
  const { command, prefixArgs } = resolveCodegenInvocation();
  execFileSync(command, [
    ...prefixArgs,
    "generate", "--winmd", winmd, "--output", output, "--class-name",
    "Windows.Win32.System.Threading.Apis,Windows.Win32.System.SystemInformation.Apis",
  ], { stdio: "pipe" });
  const require = createRequire(join(output, "package.json"));
  const { getCurrentProcessId } = require("./win32/windows/win32/system/threading");
  const { getTickCount64 } = require("./win32/windows/win32/system/system-information");
  const plan = DynWin32Function.bind({
    dll: "kernel32.dll",
    entryPoint: "GetCurrentProcessId",
    parameters: [],
    returnType: "u32",
  });
  const isPid = value => value === process.pid;
  measure("getCurrentProcessId", getCurrentProcessId, isPid);
  measure("invoke", () => DynWin32.toNumber(plan.invoke([]).returnValue), isPid);
  measure("invokeU32", () => plan.invokeU32([]), isPid);
  measure("getTickCount64", getTickCount64, value => value > 0n);
} finally {
  rmSync(dir, { recursive: true, force: true });
}
