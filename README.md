# WinPlate

WinPlate is a local-first status workspace. Each platform keeps its own UI
and lifecycle, while shared product rules and schemas live in `packages/` and
`crates/winplate-core`, and I/O stays behind a loopback-only local API on
`127.0.0.1:8765`.

The desktop clients surface GitHub activity, Codex / ChatGPT / Antigravity usage,
DeepSeek balance, QQ Mail, QWeather, a unified notification center, and a
HealthKit snapshot from the iPhone companion. WinPlate is not a hosted
product: credentials stay in privileged native processes, and the local API
binds only to `127.0.0.1:8765`.

## Platforms

| Client | Path | Role |
| --- | --- | --- |
| Windows | [`apps/Windows`](apps/Windows) | Rust + Tauri v2 desktop client (`src-tauri` + `crates/*` + WebView2 UI): frameless main window, tray, pin-able floating capsule, in-process local API (`127.0.0.1:8765`), and token-protected Health listener on TCP `8766` |
| macOS | [`apps/macOS/WinPlate`](apps/macOS/WinPlate) | Native SwiftUI/AppKit client: main window, menu bar, Keychain, login item, bundled Python local API |
| iPhone | [`apps/iOS/WinPlateHealth`](apps/iOS) | Read-only HealthKit companion: latest heart rate, today's steps and active energy; syncs to Mac or Windows |
| watchOS | [`apps/watchOS`](apps/watchOS) | Documentation boundary only until privacy, consent, and sync are designed |

Windows and macOS do not import each other's client code. iPhone talks to
Mac over an encrypted nearby-device session, or to Windows over the
narrow Health listener. It never calls the local API. The same local
session can send a non-secret desktop snapshot (weather, usage, balance)
back to the iPhone.

## Modules

| ID | Surface | Source |
| --- | --- | --- |
| `github` | Dashboard, detail, capsule | GitHub profile, contribution calendar, and activity |
| `codex` | Dashboard, detail, capsule | Local Codex / ChatGPT / Antigravity usage plus optional DeepSeek balance |
| `mail` | Detail | QQ Mail IMAP over TLS (authorization code, not the account password) |
| `notifications` | Detail, capsule | Mail, weather alerts, Codex/ChatGPT, GitHub, and system imports through one notification manager |
| `heart` | Dashboard, detail, capsule | Current HealthKit overview from iPhone; Windows also keeps a 7-day de-duplicated heart-rate trend |
| `weather` | Dashboard, detail, capsule | QWeather nowcast, forecast, and alerts |
| `network` | Capsule | Local download / upload / latency on Windows |

Settings, enablement, order, and refresh intervals all derive from the
shared module registry (`packages/core` and `crates/winplate-core`). Adding a
module is documented in [Adding a module](docs/adding-module.md).

## Network and data boundary

```text
iPhone HealthKit
  ├─ nearby encrypted session ─> macOS WinPlate
  └─ LAN HTTP + pairing token ─> Windows :8766 (health only)

apps/Windows (Tauri v2 + Rust crates/*) ──> packages/shared-types + apps/Windows/assets
apps/macOS/* ─────────────────────────────> packages/shared-types + backend/local-api (127.0.0.1:8765)
```

- Loopback port `127.0.0.1:8765` is strictly loopback-only (`axum` in-process on
  Windows, FastAPI/Uvicorn subprocess on macOS). Do not expose it on a LAN
  interface.
- Windows Health sync is a separate listener on port `8766`. It validates
  a per-installation pairing token, accepts the current overview (not raw
  HealthKit objects), and does not proxy the local API.
- Secrets stay in Windows DPAPI (`CryptProtectData` via `winplate-settings`) or
  the macOS Keychain. Renderer code never receives plaintext secrets.
- Windows may persist at most seven days and 2,048 normalized heart-rate
  points for the trend chart. iPhone keeps only the latest overview for
  background retry. Neither side uploads health data to the internet.

## Repository map

| Path | Responsibility |
| --- | --- |
| [`apps/Windows`](apps/Windows) | Windows Tauri v2 client (`src-tauri`), WebView2 renderer (`src/renderer`), and Windows packaging scripts |
| [`crates`](crates) | Rust workspace crates (`winplate-core`, `winplate-settings`, `winplate-local-api`, `winplate-monitors`, `winplate-health-sync`) |
| [`apps/macOS/WinPlate`](apps/macOS/WinPlate) | Native SwiftUI/AppKit macOS client |
| [`apps/iOS/WinPlateHealth`](apps/iOS/WinPlateHealth) | iPhone HealthKit companion |
| [`apps/watchOS`](apps/watchOS) | Future watchOS boundary |
| [`backend/local-api`](backend/local-api) | Python FastAPI local API used by `apps/macOS` and cross-platform backend checks |
| [`packages/core`](packages/core) | Shared JS module registry, notification rules, digest, heart-rate history |
| [`packages/shared-types`](packages/shared-types) | Versioned JSON schemas & notification taxonomy |
| [`packages/icons`](packages/icons) | Platform-neutral notification icon keys & SVG renderer |
| [`docs`](docs) | Architecture and product decisions |

## Setup

From the repository root, with Node.js 22+, Python 3.12 (for backend/macOS
checks), and stable Rust (`rustfmt`, `clippy`, `tauri-cli` 2.x on Windows) on
`PATH`:

```sh
npm install
npm run venv:create
npm run backend:install
```

The repository records the Node/Python baseline in `.node-version` and
`.python-version`, and pins Rust dependencies in `Cargo.lock`. CI uses those
same baselines.

The native Apple targets require macOS 14 or later with Swift tools 5.10 for
the macOS client, and iOS 17 or later for the iPhone companion. The iOS target
requires full Xcode and a physical iPhone for HealthKit validation.

iPhone development is Xcode-only. Open
`apps/iOS/WinPlateHealth/WinPlateHealth.xcodeproj`, sign with your team,
and run on a physical iPhone. See the [iOS client guide](apps/iOS/README.md).

## Common commands

| Goal | Command |
| --- | --- |
| Run the Windows Tauri client in development | `npm run dev` |
| Run Rust formatting, clippy, and workspace tests | `npm run check:rust` |
| Test the full Windows stack (Rust + JS + backend checks) | `npm run windows:test` |
| Build and install the canonical Windows application | `npm run windows:app` |
| Stage the Windows web assets into `.build/web` | `npm run build:web --workspace @winplate/windows` |
| Run the Python local API in development (macOS) | `npm run backend` |
| Test the Python local API | `npm run backend:test` |
| Run the full JavaScript, workspace, and backend checks | `npm run check` |
| Audit shipped runtime npm dependencies | `npm run audit:runtime` |
| Test the native macOS client | `npm run macos:test` |
| Compile the iOS client | GitHub Actions `iOS / simulator compile` job |
| Build the canonical macOS application | `npm run macos:app` |

`npm run macos:app` installs the only launchable macOS bundle at
`~/Applications/WinPlate.app`. The repository's
`apps/macOS/WinPlate/.build/WinPlate.app` path is a symlink to that installed
application and must not become a second bundle.

`npm run windows:app` runs `npm run windows:test`, builds the Tauri v2 NSIS
per-user installer (`WinPlate_<version>_x64-setup.exe`), installs the canonical
application at `%LOCALAPPDATA%\WinPlate\winplate-desktop.exe` (refreshing the
Start menu and desktop shortcuts), launches it, and probes both
`http://127.0.0.1:8765/api/health` and `http://127.0.0.1:8766/health`. The
Windows app ships as a native binary with zero Python or Electron/Node runtime
dependencies.

## Pair iPhone Health

**macOS.** In WinPlate settings, use the six-digit Health pairing code stored
in Keychain. The Mac browses for WinPlate Health on the local network.

**Windows.** Open Health, copy a Windows receive address on the same LAN as
the iPhone, paste it into the iPhone app's WinPlate communication card, and
allow WinPlate through the Windows Firewall for private networks. Multiple
addresses can appear (Wi-Fi, Ethernet, VPN, virtual adapters); try another
displayed address if the iPhone cannot connect.

## Documentation

- [Architecture](docs/architecture.md)
- [Platform roadmap](docs/platform-roadmap.md)
- [Notification center](docs/notification-center.md)
- [Adding a module](docs/adding-module.md)
- [Dependency maintenance](docs/dependency-maintenance.md)
- [Security boundaries](SECURITY.md)
- [Whole maintenance round review](docs/verification/2026-09-22-maintenance-closeout.md)
- [Current verification record](docs/verification/2026-09-23-maintenance-followup.md)
- [Historical verification archive](docs/verification/archive/README.md)
- [Windows client guide](apps/Windows/README.md)
- [macOS client guide](apps/macOS/README.md)
- [iOS Health guide](apps/iOS/README.md)
- [Local API guide](backend/local-api/README.md)
