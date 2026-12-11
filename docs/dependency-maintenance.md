# Dependency maintenance

WinPlate uses automated dependency update pull requests, but does not enable
blind auto-merge for application or packaging dependencies. Every update must
pass the repository checks and be reviewed for platform packaging impact.

For the historical 2026-10-16 Electron dependency verification, see
[the October dependency verification](verification/2026-10-16-dependency-security.md).
That record supersedes the earlier September exception described below.

## Automation

- `.github/dependabot.yml` checks npm workspaces, the Cargo workspace, and the
  macOS local API's pip runtime requirements every Monday.
- Dependabot groups production npm updates (`runtime-dependencies`), npm
  development test tooling (`development-toolchain` for `jsdom`), Cargo
  version updates (`rust-dependencies`), and Python runtime requirements
  (`backend-runtime`) so related updates arrive in clean PRs instead of noisy
  per-package PRs.
- The Windows and macOS CI jobs run `npm run audit:runtime` and
  `npm run audit:all` after installation. Both must remain at zero
  vulnerabilities.
- The CI jobs also run the Rust (`npm run check:rust` and
  `cargo tauri build --no-bundle` on Windows), JavaScript, workspace, backend,
  and native macOS checks after dependency installation.

## Review policy

1. Review the generated lockfile (`package-lock.json` or `Cargo.lock`) together
   with the manifest change.
2. Run `npm run windows:test` (or `npm run windows:app`) on Windows when Rust
   crates or Windows frontend dependencies change.
3. Run the macOS packaging workflow after native or embedded-runtime
   (`backend/local-api/requirements.txt`) changes.
4. Treat production dependency advisories as blocking until fixed or replaced.
5. Treat development-only test-toolchain advisories as a tracked exception only
   when the affected package is not shipped and the runtime audit remains
   clean; re-evaluate the exception on every Dependabot update.

## Resolved packaging advisories

On 2026-09-23 the two previously tracked high-severity packaging findings
were fixed in the lockfile: `@xmldom/xmldom` 0.8.13 -> 0.8.15 and `js-yaml`
4.3.1 -> 4.3.2. Both updates satisfy the existing dependency ranges; no
override, major-version replacement or advisory suppression was required.
The lockfile also now matches the manifest's existing exact Electron 44.4.3
constraint; Electron itself was not upgraded in this follow-up.

The full `npm audit --json` returned zero vulnerabilities, `npm ls` confirmed
both installed versions, and the Windows build produced the NSIS installer
after successfully probing the standalone backend. No exception remains for
these two findings. Audit results are time-specific and must be checked again
on future dependency updates. See the
[verification record](verification/2026-09-23-maintenance-followup.md) for the
commands and the distinction between packaging and installed-app acceptance.
