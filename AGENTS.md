# Peep

<!-- clean-code-agents:start -->
## Agent rules: non-inferable project facts only

If a tool can enforce a rule, it lives in a check, not here. If an agent can
read a fact from the code, it does not belong here.

### Commands (CI runs exactly these; run locally only what you touched)
- App (apps/native): `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked --bin peep`; end to end: `cargo run --bin peep-eco` (needs LiveKit dev on :7880 and room-api)
- Servidor e Peep Music (apps/api): `gofmt -l .`, `go vet ./...`, `go test ./...`
- Site (apps/web): `bun run fmt`, `bun run lint`, `bun run check`, `bun test`, `bun run build`
- Release: `scripts/release.sh patch|minor|X.Y.Z` from main

### Architecture
- Features live in their own module (`apps/native/src/<feature>.rs` + `<feature>/`, `apps/api/cmd/<service>`); UI screens under `apps/native/src/app/`; shared look only in `theme.rs`.

### Verify before you declare done
- Run the tests covering what you touch first, then again after; never done on red.
- Existing tests are the spec: never weaken, skip, or delete one. Bug fix gets a regression test that fails without the fix.
- Refactors go in their own commit. Never loosen validation as a side effect.

### Non-standard practices in this repo
- Full builds and suites run on GitHub Actions, not on the dev machine. Local `cargo` only under `nice -n 19` with `CARGO_BUILD_JOBS=4`.
- Native builds need clang, alsa-lib and a CUDA toolkit path (`CUDA_HOME`); see `.github/workflows/native-teste.yml` for the exact setup.
- One Trail card per branch and PR: commits start with the card code (`PEEP-NN`), PR title `[PEEP-NN] Title`.
- UI text is Portuguese and clean: labels and data only, no explanatory sentences on screen.
- Never open windows, tray icons, sounds or the screen-share portal in the owner's session: test in a private headless sway (`WLR_BACKENDS=headless`, own `XDG_RUNTIME_DIR`).

### Known failure points
- Updates are verified with minisign against the key in `apps/native/src/update.rs`; the signing key is the `TAURI_SIGNING_PRIVATE_KEY` secret. Never change one without the other.
- Room lists reach other apps through the room-api SSE (`/rooms/events`) behind Cloudflare; a buffering proxy silently turns it back into 5 s polling.
- Peep Music deploys as its own Coolify app so API deploys never cut playback; keep it separate.
<!-- clean-code-agents:end -->
