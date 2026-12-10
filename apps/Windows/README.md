# WinPlate for Windows

This is the Windows-native Tauri v2 + Rust desktop client (`winplate-desktop`).
It owns the WebView2 windows (`main`, `floating`, `tooltip`), system tray,
Start menu `AppUserModelID` registration, DPAPI settings store, embedded local
API (`127.0.0.1:8765`), Health sync listener (`0.0.0.0:8766`), and Windows
system monitors without shipping Python, PyInstaller, Electron, or Node.js.

## Architecture

- **Rust workspace crates** (`crates/`):
  - `winplate-core`: taxonomy, module registry, notifications, local digest,
    heart-rate history & CSV export.
  - `winplate-settings`: `%APPDATA%\WinPlate` path resolution, Windows DPAPI
    secret storage, `settings.json` / `service-settings.json` /
    `health-sync-token.json`, and legacy `HKCU\Environment` / `appearance.json`
    migration.
  - `winplate-local-api`: `rusqlite` SQLite storage (`winplate.db`), QQ Mail
    IMAP/TLS + MIME parser, QWeather REST + Ed25519 JWT + alerts, GitHub
    GraphQL/REST, Windows `wpndatabase.db` + ChatGPT UIA/log notification
    importers, and loopback `axum` router (`127.0.0.1:8765`).
  - `winplate-monitors`: Codex (`codex app-server` + `.codex/logs*.sqlite`),
    Antigravity (`agy` + `transcript.jsonl`), DeepSeek balance, and Win32 IP
    Helper (`GetIfTable2` + `IcmpSendEcho`) network speed monitor.
  - `winplate-health-sync`: LAN HTTP listener (`0.0.0.0:8766`), pairing URLs,
    Windows Firewall rule, and `health-heart-rate-history.json` persistence.
- **Tauri shell** (`apps/Windows/src-tauri/`): `winplate-desktop` binary,
  capabilities, Win32 window styles (`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`,
  `WS_EX_TRANSPARENT`), tray menu, and 59 `#[tauri::command]` handlers.
- **WebView2 renderer** (`apps/Windows/src/renderer/` & `src/shared/`): staged
  into `apps/Windows/.build/web/` by `apps/Windows/scripts/build-web.mjs`,
  using `tauri-bridge.js` to provide `window.winplate`.

## Health sync

The Health module receives the current HealthKit snapshot from the WinPlate
iPhone app over a dedicated LAN HTTP listener on port `8766`. The local API
stays loopback-only on `127.0.0.1:8765` and is not exposed on the LAN.

To pair:

1. Open Health in WinPlate (or Settings -> Health).
2. Copy an address from Windows pairing info that is on the same LAN as the
   iPhone.
3. Paste it into the iPhone app's WinPlate communication card.
4. Allow WinPlate through the Windows Firewall for private networks when
   prompted.

Windows may list several addresses when Wi-Fi, Ethernet, VPN, or virtual
adapters are present. If the iPhone cannot connect, try another displayed
address. The setup URL includes a persistent per-installation pairing token.

## Heart-rate trend

The Health detail page keeps a bounded, de-duplicated history of synchronized
heart-rate samples in `%APPDATA%\WinPlate\health-heart-rate-history.json`
(or `WINPLATE_DATA_DIR`): up to seven days and at most 2,048 normalized
time/value points. It never stores original HealthKit objects.

The heart-rate trend card can show the last 24 hours or seven days, with
average, high, low, and hover details. The rest of the page still shows the
latest snapshot, freshness, and communication diagnostics.

## Installed application

From the repository root:

```powershell
npm run windows:app
```

This runs `npm run windows:test` (Rust formatting/clippy/tests + JS/workspace +
backend tests), builds a per-user Tauri v2 NSIS installer, installs WinPlate at
`%LOCALAPPDATA%\WinPlate\winplate-desktop.exe`, refreshes the Start menu and
desktop shortcuts, launches the installed app, and verifies both
`http://127.0.0.1:8765/api/health` and `http://127.0.0.1:8766/health`.

Use the installed desktop or Start menu shortcut for normal use. `npm run dev`
runs `cargo tauri dev` for local development. Settings and the SQLite database
stay in `%APPDATA%\WinPlate` across application updates.

## Platform boundary

macOS is implemented independently in `apps/macOS/WinPlate` with SwiftUI and
AppKit. This workspace must not import or package macOS client code, and shared
asset paths under `apps/Windows/assets/{qweather-icons,weather-scenes}` remain
in place because the macOS packaging script bundles them directly.
