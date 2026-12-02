# Explorer Lite

[![Release](https://img.shields.io/github/v/release/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite?style=flat-square)](https://github.com/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/ci.yml?style=flat-square&label=CI)](https://github.com/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6?style=flat-square&logo=windows)](https://microsoft.com)

**A lightweight, classic-style file manager for Windows.**

Combines native Windows Shell components with in-process Win32 API detours to restore a fast, zero-bloat, Win32 Classic browsing experience on Windows 10+ —without modifying system files or registry themes.

## How It Works

```text
Explorer Lite (STA Main Thread)
  │
  ├── 1. In-Process Win32 Detours (HookGuard)
  │      ├── ntdll!NtOpenSection             ──> Block \ThemeSection (Classic theme)
  │      ├── combase!CoCreateInstance /      ──> Disable immersive menus & redirect
  │      │   CoGetClassObject                    modern search box to classic CLSID
  │      ├── user32!SetMenuItemInfoW /       ──> Strip MFT_OWNERDRAW from menus
  │      │   InsertMenuItemW
  │      ├── user32!GetSystemMetricsForDpi   ──> Return 0 for SM_CYFIXEDFRAME (compact bar)
  │      └── WH_CALLWNDPROC                  ──> Disable DWM window transitions
  │
  ├── 2. Embedded Address Bar (AddressBar)
  │      └─> Hosts IFileOpenDialog as a child window, clips to ReBar height,
  │          and freezes hidden dialog panes via window subclassing
  │
  ├── 3. Native File View (ShellBrowser)
  │      └─> Hosts IExplorerBrowser with IExplorerBrowserEvents callbacks
  │
  └── 4. Bidirectional Sync (EventQueue + WindowAppearance)
         └─> Synchronizes folder navigation, window title (respecting CabinetState),
             and small/large folder icons
```

## Installation

Download the latest `explorer-lite.exe` from the [Releases](https://github.com/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/releases) page and run it directly.

## Building from Source

Requires the Rust toolchain (`stable`, edition 2024) on Windows (`x86_64-pc-windows-msvc`):

```bash
git clone https://github.com/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite.git
cd explorer-lite
cargo build --release --locked
```

The compiled binary will be output to `target/release/explorer-lite.exe`.

For development with console logging enabled (debug builds retain the console subsystem):

```powershell
$env:RUST_LOG = "debug"
cargo run
```

## Notes

- **In-Process Hooking Only**: All detours apply strictly to the `explorer-lite.exe` process; no global system hooks, DLL injection, or system file modifications are performed.
- **Security Software Notice**: Because `explorer-lite` uses in-process API detours (`retour`) on Win32 system libraries, some Antivirus (AV) or EDR products may heuristically flag the binary as a false positive.
- **Non-Affiliation**: Explorer Lite is an independent, unofficial open-source project and is not affiliated with, endorsed by, or sponsored by Microsoft Corporation. Windows and File Explorer are trademarks of Microsoft Corporation.

## License

Licensed under the MIT License ([LICENSE](LICENSE)).
