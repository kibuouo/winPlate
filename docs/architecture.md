# WinPlate architecture

## Maintenance boundaries

The Windows renderer keeps window orchestration and event wiring in
`apps/Windows/src/renderer/app.js`. GitHub presentation, calendars, contribution
detail loading and repository cards belong in `githubView.js`. Its factory
receives explicit accessors for live application state: do not replace these
with snapshots, which would leave later selections or requests stale.

`styles.css` owns the window shell. Feature styles live in `styles/`:
health, dashboard, weather, GitHub, settings, mail, notifications and agent.
Responsive, tooltip and shared-control rules follow them in `index.html`.
The stylesheet links are intentionally ordered to preserve the existing CSS
cascade, including cross-feature overrides. Change ownership without casually
reordering rules, and resolve asset URLs relative to each stylesheet's directory.

The local API delegates MIME/header/body processing to `mail_content.py`,
GitHub contribution/repository transformations to `github_models.py`, and
weather descriptions to `weather_summary.py`. These modules do not own routes,
network requests or persistence. `main.py` imports the helpers to retain its
existing call surface; new domain transformations should go into their owning
module rather than expanding the API entry point.

This is incremental domain extraction, not a claim that all large files are
gone. The renderer's remaining domains, API orchestration, backend test suite
and native macOS services still have opportunities for later focused splits.

## Platform and data boundaries

WinPlate is a local-first monorepo. Platform lifecycle and UI belong in `apps/`; deterministic product rules belong in `packages/`; network, mail, weather, GitHub, and SQLite I/O belong in `backend/local-api/`.

Dependencies point inward: platform apps may consume `packages/core`, `packages/shared-types`, and `packages/icons`; shared packages must not import Electron, SwiftUI, AppKit, FastAPI, SQLite, or filesystem persistence. `apps/Windows` is Windows-only. `apps/macOS/WinPlate` is an independent SwiftUI/AppKit client that uses a loopback HTTP boundary for the local API; neither platform imports the other's client code.

The local API binds only to `127.0.0.1:8765`. It is not a hosted service and must not be exposed on a LAN interface. The Windows client has a separate, narrow health-only listener on port `8766` for the iPhone HealthKit snapshot; it validates a per-installation pairing token and does not proxy the local API. Credentials remain in privileged local processes and are never returned to renderer code. SQLite and caches remain implementation details of the local API. The installed macOS app packages the API source and its Python dependencies inside the app bundle, so it does not run the service from the source checkout.

```text
apps/Windows ──────────┐
apps/macOS/* ──────────┼─> packages/core + shared-types + icons
                       └─> backend/local-api (loopback only) + Windows health listener (8766)
```

`apps/iOS` and `apps/watchOS` remain documentation boundaries until health-data privacy, consent, retention, and synchronization are designed separately. `apps/iOS/WinPlateHealth` is deliberately independent from the backend: it reads HealthKit on iPhone and sends only the current overview to macOS over an encrypted nearby-device connection or to Windows through the narrow, token-protected health listener. Windows may retain only the bounded, normalized heart-rate sample summaries needed for its local trend chart; it does not receive or persist raw HealthKit objects.
