# WinPlate architecture

## Maintenance boundaries

The Windows renderer keeps window orchestration and event wiring in
`apps/Windows/src/renderer/app.js`, with the Tauri IPC contract isolated in
`apps/Windows/src/renderer/tauri-bridge.js`. GitHub presentation, calendars,
contribution detail loading and repository cards belong in `githubView.js`. Its
factory receives explicit accessors for live application state: do not replace
these with snapshots, which would leave later selections or requests stale.

`styles.css` owns the window shell. Feature styles live in `styles/`:
health, dashboard, weather, GitHub, settings, mail, notifications and agent.
Responsive, tooltip and shared-control rules follow them in `index.html`.
The stylesheet links are intentionally ordered to preserve the existing CSS
cascade, including cross-feature overrides. Change ownership without casually
reordering rules, and resolve asset URLs relative to each stylesheet's directory.
`apps/Windows/scripts/build-web.mjs` mirrors `src/renderer/`, `src/shared/`,
and `assets/` into `apps/Windows/.build/web/` (excluding `*.test.js`) so all
relative URLs resolve identically under Tauri's `frontendDist`.

On Windows, the Rust workspace (`crates/*` + `apps/Windows/src-tauri`) embeds
domain rules (`winplate-core`), DPAPI settings/migrations (`winplate-settings`),
SQLite/IMAP/QWeather/GitHub/notifications (`winplate-local-api`), local
monitors (`winplate-monitors`), and Health sync (`winplate-health-sync`) inside
`winplate-desktop`. Tauri IPC commands enforce window-label authorization
(`main` vs `floating` vs `tooltip`) and strict input/URL validation while
keeping the loopback `axum` server on `127.0.0.1:8765` for health probes and
contract parity.

For macOS, the Python local API (`backend/local-api`) remains the active
service implementation and delegates MIME/header/body processing to
`mail_content.py`, GitHub contribution/repository transformations to
`github_models.py`, and weather descriptions to `weather_summary.py`. These
modules do not own routes, network requests or persistence. `main.py` imports
the helpers to retain its existing call surface; new domain transformations
should go into their owning module rather than expanding the API entry point.

## Platform and data boundaries

WinPlate is a local-first monorepo. Platform lifecycle and UI belong in `apps/`
(with shared Windows Rust domain/service crates under `crates/`); deterministic
JS product rules belong in `packages/`; Python local API I/O for macOS belongs
in `backend/local-api/`.

Dependencies point inward: platform apps may consume `packages/core`,
`packages/shared-types`, and `packages/icons` (or `crates/winplate-core` in
Rust, which embeds `packages/shared-types/notification-taxonomy.v1.json`);
shared packages must not import Tauri, Electron, SwiftUI, AppKit, FastAPI,
SQLite, or filesystem persistence. `apps/Windows` is Windows-only.
`apps/macOS/WinPlate` is an independent SwiftUI/AppKit client that uses a
loopback HTTP boundary for `backend/local-api`; neither platform imports the
other's client code. Note that `apps/macOS/WinPlate/scripts/make-app.sh`
directly bundles `apps/Windows/assets/qweather-icons/icons`,
`apps/Windows/assets/weather-scenes`, `backend/local-api/winplate_local_api`,
and `packages/shared-types`, so those paths remain fixed.

The local API binds only to `127.0.0.1:8765`. It is not a hosted service and
must not be exposed on a LAN interface. The Windows client has a separate,
narrow health-only listener on port `8766` for the iPhone HealthKit snapshot;
it validates a per-installation pairing token and does not proxy the local API.
Credentials remain in privileged local processes (`winplate-settings` DPAPI on
Windows, Keychain on macOS) and are never returned to renderer code. SQLite and
caches remain implementation details of the local API. The installed Windows
Tauri binary runs in-process without Python or Node; the installed macOS app
packages the Python API source and its dependencies inside the app bundle.

```text
apps/Windows (Tauri v2 + crates/*) ──> packages/shared-types + apps/Windows/assets
                                   └─> 127.0.0.1:8765 (in-process axum) + :8766 Health listener

apps/macOS/* ────────────────────────> packages/shared-types + apps/Windows/assets
                                   └─> backend/local-api (127.0.0.1:8765 FastAPI)
```

`apps/iOS` and `apps/watchOS` remain documentation boundaries until health-data
privacy, consent, retention, and synchronization are designed separately.
`apps/iOS/WinPlateHealth` is deliberately independent from the backend: it reads
HealthKit on iPhone and sends only the current overview to macOS over an
encrypted nearby-device connection or to Windows through the narrow,
token-protected health listener. Windows may retain only the bounded,
normalized heart-rate sample summaries needed for its local trend chart; it does
not receive or persist raw HealthKit objects.
