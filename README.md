<div align="center">

<img src="assets/fluent-clipboard.svg" alt="Fluent Clipboard Logo" width="88" height="88" />

# Fluent Clipboard

**The ultra-lightweight, local-first clipboard manager for Windows 11.**  
Remembers everything you copy — text, links, images, files, audio, and videos — across restarts, using **~1 MB RAM** and **0% idle CPU**.

<p align="center">
  <a href="https://github.com/jinsu-2005/Fluent-Clipboard/releases/latest">
    <img src="https://img.shields.io/badge/Release-v1.0.0-0ea5e9?style=for-the-badge" alt="Release v1.0.0" />
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/License-GPL--3.0-10b981?style=for-the-badge" alt="GNU GPL v3.0" />
  </a>
  <img src="https://img.shields.io/badge/Platform-Windows%2011%20(x64)-0078d4?style=for-the-badge&logo=windows11&logoColor=white" alt="Windows 11 x64" />
  <a href="https://github.com/jinsu-2005/Fluent-Clipboard/actions/workflows/ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/jinsu-2005/Fluent-Clipboard/ci.yml?branch=main&style=for-the-badge&label=Build" alt="CI Status" />
  </a>
  <a href="https://github.com/jinsu-2005/Fluent-Clipboard/discussions">
    <img src="https://img.shields.io/badge/Community-Discussions-334155?style=for-the-badge&logo=github" alt="GitHub Discussions" />
  </a>
</p>

<p align="center">
  <a href="https://apps.microsoft.com/detail/9P154ZW7DLCV">
    <img src="assets/ms-store-badge.svg" alt="Get it from Microsoft Store" height="44" />
  </a>
  &nbsp;&nbsp;
  <a href="https://github.com/jinsu-2005/Fluent-Clipboard/releases/latest/download/FluentClipboard-Setup-1.0.0.exe">
    <img src="https://img.shields.io/badge/Download_Installer-Windows_11_(.exe)-0ea5e9?style=for-the-badge&logo=windows11&logoColor=white" alt="Download Windows Installer" height="44" />
  </a>
</p>

<p align="center">
  <a href="https://jinsu-2005.github.io/Fluent-Clipboard/"><strong>Website</strong></a> ·
  <a href="https://github.com/jinsu-2005/Fluent-Clipboard/releases/latest"><strong>Releases &amp; Installers</strong></a> ·
  <a href="#see-it-in-action"><strong>Demo Video</strong></a> ·
  <a href="#features"><strong>Features</strong></a> ·
  <a href="#contributing"><strong>Contribute</strong></a>
</p>

<br />

<img src="assets/screenshots/hero-showcase.png" alt="Fluent Clipboard — Full Visual Library, Preview Inspector, and Quick-Paste Widget" width="100%" />

</div>

---

## Why I Built Fluent Clipboard

Windows already ships with `Win + V`, so why build another clipboard manager?

Because in everyday work, the native `Win + V` clipboard quickly gets in your way:
- **Too short:** It only holds a handful of recent items and drops older ones as soon as you copy aggressively.
- **Wipes on restart:** The moment you restart or shut down your PC, your unpinned history is gone.
- **Loses media and files instantly:** Copied video files, audio files, screenshots, images, and multi-file selections vanish almost immediately instead of staying ready when you need them again.

I built **Fluent Clipboard** to remove that frustration completely — a clipboard that actually remembers everything you copy across restarts, handles real media and files effortlessly, feels native to Windows 11, and stays practically invisible on your system.

---

## See It in Action

<div align="center">
  <img src="assets/media/demo-preview.webp" alt="Fluent Clipboard v1.0.0 Live Desktop Walkthrough" width="100%" />
  <br />
  <sub>
    Live capture from Windows 11 ·
    <a href="https://jinsu-2005.github.io/Fluent-Clipboard/#demo"><strong>Watch full 1080p HD demo on the website ↗</strong></a>
  </sub>
</div>

---

## Features

### Instant Quick-Paste Widget (`Alt + V`)
Press `Alt + V` anywhere to summon a compact, floating Fluent popup right near your cursor (or bottom-right, bottom-left, center, or last dragged spot). Click any item or hit `Enter` to paste straight into your active app — and the widget closes itself immediately.

### Survives Restarts & Holds Everything
Unlike `Win + V`, your history stays saved locally across restarts and power-offs. It captures plain text, formatted rich text, links, screenshots, images, copied folders and files, audio files, and video files (storing smart references + real Windows thumbnails so copying a 500 MB video never eats 500 MB of RAM).

### Full Visual Library & Preview Inspector
Open the full window whenever you want to browse in a responsive **Grid** or **List**, group important clips into **Collections**, pin favorites, or open the quiet-default **Preview Inspector** to inspect images, videos, files, and metadata before pasting.

### Sub-2 ms Multilingual Search
Type to filter **10,000+ saved clips in under 2 milliseconds**. Full Unicode support out of the box, including verified Tamil (`தமிழ்`), Hindi (`हिन्दी`), emoji, code, and filenames.

### 100% Local & Privacy-First
Your clipboard never touches the cloud. There is **zero telemetry**, **zero analytics**, and **zero background network traffic**. Password managers (Bitwarden, 1Password, KeePass, Windows Security, etc.) and Windows privacy flags are ignored automatically, and optional **Windows DPAPI encryption** protects stored blobs on disk.

### Native Windows 11 Feel
Crafted in **Obsidian Dark** and **Crisp Light** themes with automatic Windows System sync, native Snap Layouts, Aero Snap, slim Fluent scrollbars, right-click menus, and custom keyboard shortcut recording.

---

## Lightweight by Design: ~1 MB RAM · 0% Idle CPU

Most modern desktop apps wrap a full web browser (Electron / WebView2) and quietly burn `150–400 MB` of RAM even while doing nothing. **Fluent Clipboard takes the opposite approach.**

| Metric | Measured Result | What It Means for You |
|---|---:|---|
| **Background RAM** *(10,000 clips saved)* | **`~0.84 – 1.24 MiB`** | Smaller than a single smartphone photo |
| **Idle CPU Usage** | **`0.00%`** | Event-driven Win32 listener — zero polling loops |
| **UI RAM After Closing Popup** | **`0 MiB` retained** | Closing the popup exits the UI process completely |
| **Quick-Paste Widget Active RAM** | **`~9.5 MiB`** | Opens in ~100 ms with zero GPU driver bloat |
| **10,000-Clip Search Speed** | **`0.80 ms` median** | Instant results as you type |

### Our Core Innovation & Widget Feel
Fluent Clipboard splits into two tiny native Rust binaries:
1. **`fluent-clipboard.exe`** — a pure Win32 background listener with **zero GUI frameworks linked**. It sleeps at `0%` CPU waiting on Windows clipboard events.
2. **`fluent-clipboard-ui.exe`** — an on-demand CPU-rendered Slint Fluent UI that pops up in ~100 ms when you press `Alt + V`, feels silky smooth without eating GPU memory, and **returns 100% of UI RAM to Windows the millisecond you close it**.

---

## Quick Comparison

| Feature | **Fluent Clipboard** | Windows `Win + V` | Typical Clipboard Managers |
|---|:---:|:---:|:---:|
| **Survives Restart & Power Off** | **Yes (Unlimited)** | Wipes unpinned | Usually yes |
| **Videos, Audio, Images & Files** | **Yes (Smart thumbnails)** | Drops quickly / limited | Partial or heavy RAM |
| **Idle Background RAM** | **`~1 MiB`** | OS managed | `30 – 300+ MiB` |
| **Idle CPU Usage** | **`0%`** | Low | Often polls / wakes |
| **Modern Windows 11 Fluent UI** | **Dark & Light Native** | Basic popup only | Dated or heavy Electron |
| **100% Offline & Open Source** | **Yes (GPL-3.0)** | Proprietary / Cloud sync | Varies |

---

## Screenshots

<table>
  <tr>
    <td align="center" width="50%">
      <img src="assets/screenshots/widget.png" alt="Quick-Paste Widget in Dark and Light themes" />
      <br /><sub><strong>Quick-Paste Widget (<code>Alt + V</code>)</strong> — Videos, Screenshots &amp; Crisp Light Mode</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/screenshots/media-grid.png" alt="Full Visual Media and Files Grid" />
      <br /><sub><strong>Visual Media &amp; Files Grid</strong> — Videos, Installers, Images &amp; Text</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="assets/screenshots/library.png" alt="Full Library and Preview Inspector in Obsidian Dark" />
      <br /><sub><strong>Obsidian Dark Library + Preview Inspector</strong></sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/screenshots/library-light.png" alt="Full Library and Preview Inspector in Crisp Light" />
      <br /><sub><strong>Crisp Light Mode</strong> — Automatic Windows Theme Sync</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="assets/screenshots/settings.png" alt="Clean Single-Line Settings" />
      <br /><sub><strong>Clean Settings</strong> — Custom Shortcuts, Behavior &amp; Privacy</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/screenshots/about.png" alt="About Fluent Clipboard v1.0.0" />
      <br /><sub><strong>About &amp; Manual Update Check</strong> — Zero Background Network</sub>
    </td>
  </tr>
</table>

---

## Releases & Download

| Channel | Package | Notes |
|---|---|---|
| **Microsoft Store (Recommended)** | [**Get it from Microsoft Store**](https://apps.microsoft.com/detail/9P154ZW7DLCV) | Official Windows 11 Store app with automatic updates |
| **Windows Installer (.exe)** | [`FluentClipboard-Setup-1.0.0.exe`](https://github.com/jinsu-2005/Fluent-Clipboard/releases/latest/download/FluentClipboard-Setup-1.0.0.exe) | Non-admin per-user setup for Windows 11 (`x64`) |
| **MSIX Package** | [`FluentClipboard-1.0.0-x64.msix`](https://github.com/jinsu-2005/Fluent-Clipboard/releases/latest/download/FluentClipboard-1.0.0-x64.msix) | Modern Windows app package |
| **All Releases & Checksums** | [GitHub Releases (`v1.0.0`)](https://github.com/jinsu-2005/Fluent-Clipboard/releases/latest) | Includes `SHA256SUMS.txt` and release notes |

---

## Tech Stack & How It Was Developed

Fluent Clipboard was built from the ground up with a strict performance budget — measuring real Windows process memory (`K32GetProcessMemoryInfo`), CPU ticks (`GetProcessTimes`), and search latency across 10,000-entry stress tests at every step rather than guessing.

- **Language & Core:** [Rust](https://www.rust-lang.org/) (`edition = 2021`) compiled with `opt-level = "z"` and full LTO
- **Windows Integration:** Native Win32 & COM/OLE APIs (`windows` crate — `AddClipboardFormatListener`, `RegisterHotKey`, Named Pipes with per-user SDDL ACLs, `IShellItemImageFactory`, DPAPI)
- **Storage & Search:** Bundled **SQLite (WAL mode)** + **FTS5** full-text index + **BLAKE3** content-addressed blob deduplication
- **Interface:** [Slint](https://slint.dev/) (`winit-software` renderer) for crisp native High-DPI rendering without GPU memory bloat
- **Packaging:** [Inno Setup 6](https://jrsoftware.org/isinfo.php) per-user installer + Windows SDK `MakeAppx` MSIX

<details>
<summary><strong>Build from source (Windows 11)</strong></summary>

```powershell
git clone https://github.com/jinsu-2005/Fluent-Clipboard.git
cd Fluent-Clipboard

# Format, lint, and test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1

# Build optimized release binaries
cargo build --release -p fluent-clipboard-host -p fluent-clipboard-ui
```

For deep dives, see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md), [`docs/PERFORMANCE_REPORT.md`](docs/PERFORMANCE_REPORT.md), [`SECURITY.md`](SECURITY.md), and [`CHANGELOG.md`](CHANGELOG.md).

</details>

---

## Contributing & Community

Fluent Clipboard is open source and built in the open — contributions of every kind are welcome!

- **Have an idea or question?** Start a thread in [GitHub Discussions](https://github.com/jinsu-2005/Fluent-Clipboard/discussions).
- **Found a bug?** Open a clear report in [GitHub Issues](https://github.com/jinsu-2005/Fluent-Clipboard/issues).
- **Want to improve code, UI, or translations?** Read [`CONTRIBUTING.md`](CONTRIBUTING.md) and open a Pull Request.

If Fluent Clipboard saves you time every day, consider giving the repo a **Star** — it helps others discover the project!

---

## License & Maintainer

Licensed under the **GNU General Public License v3.0 (`GPL-3.0-only`)**. See [`LICENSE`](LICENSE) for details.

Developed and maintained by **[Jinsu J (@jinsu-2005)](https://github.com/jinsu-2005)**.
