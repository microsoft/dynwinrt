#!/usr/bin/env node
// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
//
// Thin wrapper that invokes the platform-specific dynwinrt-codegen.exe.
// The Rust binary now emits .js + .d.ts directly (no SWC, no temp dir).

const { execFileSync } = require("child_process");
const path = require("path");

const args = process.argv.slice(2);
const pkg = require("./package.json");
const arch = process.arch === "arm64" ? "arm64" : "x64";
const exe = path.join(__dirname, "bin", arch, "dynwinrt-codegen.exe");
const env = {
  ...process.env,
  DYNWINRT_CODEGEN_PACKAGE_TARGET: "npm-js",
  DYNWINRT_CODEGEN_NPM_VERSION: pkg.version,
};

if (args[0] === "runtime-dependency") {
  console.log(`@microsoft/dynwinrt@${pkg.version}`);
  process.exit(0);
}

const isCapabilities = args[0] === "capabilities";
if (isCapabilities && args.length === 2 && args[1] === "--json") {
  const receipt = JSON.parse(execFileSync(exe, args, { encoding: "utf8", env }));
  if (!receipt.capabilities.includes("runtime-dependency")) {
    receipt.capabilities.push("runtime-dependency");
  }
  console.log(JSON.stringify(receipt));
  process.exit(0);
}

if (isCapabilities && args.length === 1) {
  const exeOutput = execFileSync(exe, args, { encoding: "utf8", env });
  const capabilities = new Set(
    exeOutput
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
  );
  capabilities.add("runtime-dependency");
  console.log(Array.from(capabilities).join("\n"));
  process.exit(0);
}

// We accept legacy flags `--source-map`, `--declaration`, `--no-declaration` for
// backwards compatibility but they are no-ops (the exe always emits .js + .d.ts).
const legacyFlags = new Set(["--source-map", "--declaration", "--no-declaration"]);
const exeArgs = isCapabilities ? args : args.filter((arg) => !legacyFlags.has(arg));

try {
  execFileSync(exe, exeArgs, { stdio: "inherit", env });
} catch (e) {
  process.exit(e.status ?? 1);
}
