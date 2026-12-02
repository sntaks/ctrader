# Deriv Copy Trader

Tauri 2 + Rust desktop app that copies a master Deriv account's next trade to a follower account when the master's win/loss log matches a pattern. See `docs/PLAN.md`.

## Develop

```sh
npm install
npm run tauri dev
```

- Rust tests: `cargo test --manifest-path src-tauri/Cargo.toml` (also regenerates `src/lib/bindings.ts`)
- Frontend check: `npm run check`
- Release bundles: `npm run tauri build`

Linux needs `libwebkit2gtk-4.1-dev` and `libsecret-1-dev`.

Build-time env: `DERIV_APP_ID` (the Deriv PAT app ID).
