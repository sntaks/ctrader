# Shadowtrade

Tauri 2 + Rust desktop app that copies a master Deriv account's next trade to a follower account when the master's win/loss log matches a pattern. See `docs/PLAN.md`.

## Develop

```sh
npm install
npm run tauri dev
```

- Rust tests: `cargo test --manifest-path src-tauri/Cargo.toml` (also regenerates `src/lib/bindings.ts`)
- Frontend check: `npm run check`
- Release bundles: `DERIV_APP_ID=<id> npm run tauri build`

Linux needs `libwebkit2gtk-4.1-dev`. Tokens are kept in the OS keychain (Secret Service on Linux, Credential Manager on Windows).

Build-time env: `DERIV_APP_ID` (the Deriv PAT app ID). Release builds refuse to compile without it; CI reads it from the `DERIV_APP_ID` secret. For local runs: `DERIV_APP_ID=<id> npm run tauri dev`.

## Release

1. Bump `version` in `package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml` (CI checks they match the tag).
2. Tag `main` and push: `git tag v0.1.0 && git push origin v0.1.0`.
3. CI builds Windows (MSI, NSIS) and Linux (deb, AppImage) and attaches them to a **draft pre-release**. Review it on GitHub and publish it.

The app icon is drawn in `src-tauri/icons/source.svg`; regenerate the platform icons with `npm run tauri icon src-tauri/icons/source.svg`.
