# Privacy & Security Policy

**Last Updated:** 2026-12-30  
**Applies to:** Fluent Clipboard `v1.0.0` and later

---

## Our Privacy Promise

Your clipboard regularly holds sensitive information. **Fluent Clipboard** is built around five strict rules:

1. **Explicit Opt-In:** Clipboard monitoring stays **Off** until you turn it on during first launch.
2. **100% Local-First, Zero Telemetry:** Your clipboard history never leaves your PC. The background service (`fluent-clipboard.exe`) links zero HTTP, TLS, or network libraries and never opens a network socket. The only network request in the entire app is a single manual HTTPS check via Windows-native WinHTTP when *you* click **Check for updates** on the **About** page.
3. **Automatic Password Manager Protection:** Fluent Clipboard checks Windows clipboard privacy flags and the source app *before* reading any clipboard bytes.
4. **Strict Input Safety:** All clipboard data and OLE virtual files are treated as untrusted input with strict memory/dimension caps and path-traversal sanitization.
5. **Honest Encryption Disclosure:** Optional Windows DPAPI encryption is documented transparently, including what it protects and what it does not.

---

## Automatic Privacy Exclusions

When **Ignore password managers** is enabled (default **On**), Fluent Clipboard immediately ignores clips from:

- **Windows Clipboard Privacy Signals:** `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory = 0`, and `Clipboard Viewer Ignore`.
- **Password Managers & OS Security Prompts:** Bitwarden, 1Password, KeePass, KeePassXC, Proton Pass, Dashlane, LastPass, NordPass, Enpass, RoboForm, Windows Security, CredentialUIBroker, and LockApp.
- **Advisory Secret Detection:** Common API keys and tokens (OpenAI, Stripe, GitHub PATs, AWS keys, Slack tokens, PEM private keys) are automatically redacted from previews and omitted from full-text search indexes.

---

## Optional Windows DPAPI Encryption

When **Encrypt saved history** is turned on in Settings:

- Stored payload blobs (`blobs/<aa>/<hash>.dpapi`) are encrypted with your Windows user account credentials (`CryptProtectData` with `CRYPTPROTECT_UI_FORBIDDEN` and per-item entropy), and existing unencrypted blobs are migrated in the background.
- **Protects against:** Another Windows user account on the same PC, or someone copying raw blob files off your drive without your Windows user credentials.
- **Does NOT protect against:** Malware already running under your logged-in Windows user account (which can call `CryptUnprotectData` as you) or live memory inspection while an item is open on screen.
- **Search Index Trade-Off:** Sensitive-flagged items are redacted and omitted from `items_fts`. For normal unflagged items, external blobs are DPAPI-encrypted while search tokens inside `fluent-clipboard.db` remain locally indexed so instant sub-2 ms search keeps working.

---

## Hardened Local IPC

Communication between `fluent-clipboard.exe` and `fluent-clipboard-ui.exe` runs exclusively over a local Windows Named Pipe (`PIPE_REJECT_REMOTE_CLIENTS`) locked down with a per-user Windows SDDL DACL (`D:(A;;GA;;;<UserSID>)(A;;GA;;;SY)`), blocking both remote connections and other local Windows accounts at the OS kernel level.

---

## Reporting a Vulnerability

If you discover a security or privacy issue in Fluent Clipboard, please do **not** post exploit details in a public issue. Email the maintainer directly at `jinsu.j2005@gmail.com` or open a private GitHub Security Advisory on [jinsu-2005/Fluent-Clipboard](https://github.com/jinsu-2005/Fluent-Clipboard/security/advisories).
