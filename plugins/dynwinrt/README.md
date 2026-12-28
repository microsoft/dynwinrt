# dynwinrt agent plugin

The [dynwinrt skill](skills/dynwinrt/SKILL.md) helps you choose a Windows API,
generate typed bindings and handle native lifetimes and errors in Node.js,
Electron, TypeScript or Python. Install it with **one** of these clients.
The plugin provides guidance; install the runtime and generator in your project.

### GitHub Copilot CLI

```sh
copilot plugin marketplace add microsoft/dynwinrt
copilot plugin install dynwinrt@dynwinrt
```

### Claude Code

```sh
claude plugin marketplace add microsoft/dynwinrt
claude plugin install dynwinrt@dynwinrt
```

### Codex

```sh
codex plugin marketplace add microsoft/dynwinrt
codex plugin add dynwinrt@dynwinrt
```

Try: "Use dynwinrt to generate Windows.Foundation.Uri for my project and
print the host of `https://example.com/path`."
