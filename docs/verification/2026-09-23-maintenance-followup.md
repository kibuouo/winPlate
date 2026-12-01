# Maintenance follow-up verification — 2026-09-23

Baseline: `16c441c9f91bfb22e01071043741d1b768c4e566` plus this follow-up's
lockfile update and domain extraction. Results below are local Windows
evidence, not a claim that a new remote CI run or release installation passed.
This record supersedes the open packaging-advisory status in the
[previous closeout ledger](2026-09-22-maintenance-closeout.md).

## Dependency repair

- Updated indirect build dependencies within their existing allowed ranges:
  `@xmldom/xmldom` 0.8.13 -> 0.8.15; `js-yaml` 4.3.1 -> 4.3.2.
- `npm ls @xmldom/xmldom js-yaml`: passed with both patched versions and no
  invalid dependency nodes. No overrides were introduced.
- `npm audit --json --fetch-timeout=20000 --fetch-retries=1`: exit 0, empty
  vulnerabilities object, zero vulnerabilities at every severity, including
  development dependencies. An initial network/TLS failure was retried; only
  the successful audit is used as evidence.
- Electron remains 44.4.3 and electron-builder remains 26.15.3. npm also
  reconciled the lockfile's workspace Electron range with the manifest's
  existing exact version.

## Large-file boundaries

- Extracted GitHub rendering, contribution calendars and detail loading from
  `app.js` into `githubView.js`, with explicit live-state accessors.
- Reduced `styles.css` from roughly 189 KB to 15 KB by moving contiguous rules
  into eleven feature/shared stylesheets. `index.html` preserves the original
  cascade order; weather asset paths account for the deeper directory.
- Extracted mail parsing, GitHub model transformations and weather summaries
  from API `main.py` into `mail_content.py`, `github_models.py` and
  `weather_summary.py`. Existing imports/call sites remain compatible.
- `app.js` is still roughly 307 KB and `main.py` 117 KB. These are meaningful
  domain splits, not completion of every possible large-file refactor. Native
  macOS services and the backend test suite were not split in this follow-up.
- Ownership and cascade constraints are documented in
  [architecture](../architecture.md#maintenance-boundaries).

## Executed checks

- `npm run check`: passed, covering existing JavaScript syntax, tooling,
  Windows, workspace and backend checks (111 backend tests).
- One-off equivalence checks passed for the concatenated CSS rules and asset
  paths, and for extracted GitHub rendering output and selection state.
  CSS comparison normalizes blank lines and the intentional asset-path change;
  HTML comparison normalizes formatting whitespace.
- No new test files were added. Existing style/source checks now read the
  extracted files and the stylesheet order declared by `index.html`.
- `powershell -NoProfile -ExecutionPolicy Bypass -File
  apps/Windows/scripts/make-app.ps1 -SkipTests -SkipInstall -SkipLaunch`:
  exit 0. The existing suite had already passed, so only its duplicate run was
  skipped. Backend packaging and its loopback health probe were not skipped.
  PyInstaller 6.22.3 built the standalone API; electron-builder generated
  `apps/Windows/dist/WinPlate-Setup-0.3.0.exe` (183,348,642 bytes).
- Inspected `dist/win-unpacked/resources/app.asar`: all 27 local HTML-linked
  resources are present and byte-identical to source. All three new backend
  modules in the packaged fallback source also match the repository.
- `git diff --check`: passed.

## Acceptance limits

The installer was built, not installed or launched. This check did not replace
the user's installed application or perform interactive UI acceptance.
No native macOS or iOS source changed. Native tests, canonical macOS bundle
installation/codesigning and physical iPhone checks were not run on this
Windows machine; prior CI results do not stand in for verification of this
new working tree.
