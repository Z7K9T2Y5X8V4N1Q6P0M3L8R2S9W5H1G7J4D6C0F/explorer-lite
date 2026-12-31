# Explorer Lite

[![Release](https://img.shields.io/github/v/release/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite?style=flat-square)](https://github.com/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/ci.yml?style=flat-square&label=CI)](https://github.com/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6?style=flat-square&logo=windows)](https://microsoft.com)

**Just a "native" file manager for Windows.**

Combines native Windows Shell components with in-process Win32 API hooks to restore a fast, zero-bloat, Win32 Classic browsing experience on Windows 10+.

<details>
<summary><b>Screenshots</b> <i>(Click to expand)</i></summary>

**Light Mode**
![Explorer Lite - Light Mode](assets/screenshot_light.png)

**Dark Mode (Beta)**
![Explorer Lite - Dark Mode (Beta)](assets/screenshot_dark.png)

</details>

## Installation

You can download the app from the Microsoft Store:

<a href="https://apps.microsoft.com/detail/9p4wdc22zpq7?hl=en-US">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://get.microsoft.com/images/en-us%20dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="https://get.microsoft.com/images/en-us%20light.svg" />
    <img src="https://get.microsoft.com/images/en-us%20dark.svg" width="200" alt="Get it from Microsoft" />
  </picture>
</a>

Alternatively, download the latest `explorer-lite.exe` from the [Releases](https://github.com/Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F/explorer-lite/releases) page and run it directly.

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

## Disclaimer

- **Security Software**: Because `explorer-lite` uses in-process user-mode hooking (inline detours, IAT patching, and Windows hooks), some AV/EDR products may heuristically flag it as a false positive.
- **Non-Affiliation**: Explorer Lite is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Microsoft Corporation. Windows and File Explorer are trademarks of Microsoft Corporation.

## License

Licensed under the MIT License ([LICENSE](LICENSE)).
