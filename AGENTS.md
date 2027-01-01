# AGENTS.md — Silent Room EQ Optimizer

## Release & Automatic Changelog Policy

Whenever a new release (e.g. `v0.1.0`, `v0.2.0`, ...) is created or updated in this repository, **always** follow this workflow:

1. **Bump version numbers** (for a new release tag):
   - `package.blood` (`version: "X.Y.Z"`)
   - `src/updater.blood` (`CURRENT_VERSION = "X.Y.Z"`)
   - `scripts/build-macos-app.sh` (`CFBundleShortVersionString`)
   - `scripts/install-windows.ps1` (`DisplayVersion`)
2. **Write a concise GitHub Release description** listing the most important user-facing changes (grouped by Features / Fixes / Improvements).
3. **Automatically update `CHANGELOG.md` from the GitHub Release description**:
   - Every release entry in `CHANGELOG.md` MUST mirror the GitHub Release description (`body`) for that tag, ordered newest-first (`## vX.Y.Z (YYYY-MM-DD)`).
   - When creating a release via `gh release create <tag> ... --notes "..."` (or updating via `gh release edit <tag> --notes "..."`), sync the exact same changelog section into `CHANGELOG.md` (or pull it via `gh release view <tag> --json body -q .body`) and commit `CHANGELOG.md` to `main`.
4. **Build & upload platform assets** for Auto-Update:
   - **Windows**: `scripts/install-windows.ps1 -Rebuild` → upload `silent-room-eq-optimizer.exe` (`gh release upload <tag> silent-room-eq-optimizer.exe --clobber`).
   - **macOS**: `bash scripts/release-macos.sh <tag>` → builds `Silent Room EQ.app`, packages `target/Silent-Room-EQ-macos.zip`, and uploads it to `<tag>`.
5. **Verify before tagging**:
   - Run `blood test` and ensure all tests (including UI layout lint tests) pass.
