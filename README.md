<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty Fetch: Queue, schedule and resume downloads"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty Fetch</h1>
<p align="center">
  <a href="https://github.com/rusty-win-tools/Fetch/actions/workflows/windows.yml"><img src="https://github.com/rusty-win-tools/Fetch/actions/workflows/windows.yml/badge.svg?branch=main" alt="Windows CI and release"></a>
  <a href="https://github.com/rusty-win-tools/Fetch/actions/workflows/security.yml"><img src="https://github.com/rusty-win-tools/Fetch/actions/workflows/security.yml/badge.svg?branch=main" alt="Repository security"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

Queue, schedule and resume downloads.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/Fetch/releases/latest/download/Fetch-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/Fetch/releases/latest/download/Fetch-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/Fetch/releases/latest/download/Fetch-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/Fetch/releases/latest/download/Fetch-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty Fetch** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the **entire ZIP** into a new folder and run `Fetch.exe`. Keep `rusty-fetch-engine.exe`, the runtime, resources and subfolders together.

Both formats contain the WinUI 3 app, its local Rust engine, .NET and the Windows App SDK.
`Fetch.exe` alone is not a portable copy. To check the download in PowerShell, run
`Get-FileHash .\Fetch-windows-x64.msi -Algorithm SHA256`, replacing the filename with your MSI or ZIP.
Compare the hash with the entry in [SHA256SUMS.txt](https://github.com/rusty-win-tools/Fetch/releases/latest/download/SHA256SUMS.txt) from the same release.

## Using Fetch

Press **Ctrl+N** and paste up to 500 HTTP or HTTPS addresses, one per line.
Import UTF-8 `.txt` lists and `.url` internet shortcuts using **Import list**,
drag and drop, or `Fetch.exe --handoff "C:\Example\links.txt"`. Review the
links, destination and schedule. Nothing starts from a drop or browser message.
For one file, optionally choose a filename and paste the publisher's SHA-256
digest. The default keeps both copies by numbering collisions; a custom name
must be free. Fetch does not overwrite or run files.

Use **Now**, **In 1 hour**, **Tomorrow**, or enter local `YYYY-MM-DD HH:MM`.
Keep Fetch open for a scheduled start. Due jobs run on reopening. **Preferences**
sets the concurrency, bandwidth per transfer (KiB/s) and automatic retries for
network interruptions. Pause and resume a transfer to pick up a new speed limit.
Select a transfer to pause, prioritize, resume, restart from scratch or remove
it. **Pause queue** is separate from a task's own pause state.

Resuming uses the server's validators and checks the exact byte range. A new
version, an incompatible redirect, a missing validator or a server that ignores
ranges can require a full download. Invalid ranges and checksum mismatches never
publish a partial result. Fetch records the Windows Internet zone on completion;
choose an NTFS download folder. Use **Show in folder** to locate the result.
**History** keeps SHA-256 values and completion times. Removing history leaves
the downloaded files intact.

## Chrome and Microsoft Edge

1. Run Fetch from its permanent install location. Choose **Browser**, select
   your browser and **Export extension**. The folder path is copied.
2. Open `chrome://extensions` or `edge://extensions`, enable Developer mode,
   click **Load unpacked**, and choose that folder. Copy the displayed ID.
3. Paste the ID into Fetch and choose **Connect**. Right-click a link or a
   page and send its address to Fetch. The extension badge shows **OK** when
   accepted. An exclamation mark means the address or registration needs review.
4. To disconnect, choose the browser and **Disconnect**, then remove the
   extension in the browser. Do this before moving or uninstalling the app.

The optional extension uses only context menus and native messaging. Connection
registers the `com.rusty.fetch` host for that browser under the current user's
`Software` registry key and allows only the configured extension origin. No
cookies, logins, request headers or browser history are shared. Protected pages
may redirect to a login page instead of a file. Use direct download links.

Queue entries and history include full URLs (possibly private query strings)
in `%LOCALAPPDATA%\Rusty\Fetch.WinUI\queue.json`. Pending browser links are held
in the local `inbox` until reviewed in the app. Partial data and a validator
sidecar sit next to the destination. Removing an unfinished item discards its
partial file. Check source URLs before queuing. A completed SHA-256 value is
not publisher authentication by itself.

## App updates

**App updates > Check for updates** compares this copy with the latest stable release on GitHub.
Turn on **Check automatically** for daily checks while the app is open and an in-app notice for each new version.
Checks are optional and off by default. They request only this app's public release address, never upload
your files or install anything. Check preferences and results are saved locally.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

To reuse inputs, drop them into the app first. **Attach last drop** adds up to
64 local paths to a draft. Saving records the paths in plain text, not the files
or unsaved changes. Review the list and use **Open inputs in this view** to send
it through the normal drop handler. Existing format and item limits still apply.
Removing a workset never removes source files.

## WinUI 3 and local builds

The Windows downloads use WinUI 3 and a local Rust engine. Settings and
Worksets live in `%LOCALAPPDATA%\Rusty\Fetch.WinUI`, separate from the classic app.

For a framework-dependent build, use the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustyFetch.csproj -c Release -r win-x64 -p:Platform=x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `Fetch.exe` in the build output. Keep `rusty-fetch-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

For a self-contained build, run `.\release.ps1` from the repository root.
It checks the Rust engine, publishes the WinUI project and verifies the ZIP
under `dist`. The root Cargo project also contains the classic interface.
GitHub Actions builds x64 and ARM64, checks the installers against the ZIPs,
and publishes both formats and checksums only for the PR merge at the tip of `main`.

## Build

Use stable Rust with the MSVC toolchain, Visual Studio C++ build tools and the Windows SDK. Run `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings`.

For a native WinUI build, run `.\release.ps1 -Architecture x64` or `.\release.ps1 -Architecture arm64` with the corresponding Rust target and MSVC libraries installed. Run tests on the target architecture when cross-compiling.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 10 SDK:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks every installed file against the ZIP before writing
the MSI to `dist`.
