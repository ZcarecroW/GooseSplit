# Rules for changes in this repository

GooseSplit is a Windows-only desktop app in pure Rust (egui/eframe) that lets chosen apps go around a VPN, a headless CLI over the same engine, and nothing else: no handwritten JavaScript or TypeScript, no Tauri, Electron or web view. The traffic itself is handled by Mullvad's split tunnel driver, shipped unmodified in `driver/`.

## Layout

```text
crates/ core (L0) | engine, splitdrv, winsys (L1) | ui-egui (L2)
apps/   goosesplit (desktop) | goosesplit-cli (headless) | goosesplit-probe (connection test helper)
driver/ the signed driver files, their licences and where they came from
xtask/  ci | layers
```

- `core`: the configuration (profiles, rules, settings) and its file format. No I/O.
- `engine`: the session, undo and the command catalog. No I/O, no Windows.
- `splitdrv`: the agent for the driver: install, IOCTLs, adapters, the agent thread. Windows APIs, `unsafe`.
- `winsys`: views of Windows (running apps, Store apps, icons, fonts, firewall rules, connections), autostart, and the update (WinHTTP, download, the hand-over to Windows Installer). Windows APIs, `unsafe`.
- `ui-egui`: the window. `controller.rs` is the app without a window; `backend.rs` keeps slow work off the frame.

A crate depends only on strictly lower layers, and nothing below `ui-egui` uses egui, eframe, winit or rfd. Register a new crate in `xtask/src/main.rs` (`LAYERS`). `docs/architecture.md` has the details.

## Conventions

1. **Every change to the configuration is an engine command.** Add a `CommandSpec` with its `run` function and its parameter names (`.takes(&[…])`; any other name is refused) in `crates/engine/src/commands.rs`, and one line in `crates/ui-egui/src/menus.rs` if it belongs in a menu. Panels call `controller.run(id, params)`; they never touch the document. A command run with no parameters uses defaults and never opens a dialog: it acts on the selected rule or the active profile.
2. **Command ids are stable API.** Rename labels freely, never ids. UI-only commands (pickers, dialogs, appearance, quitting) start with `ui.` and live in `crates/ui-egui/src/menus.rs`.
3. **The frame never blocks, and frames are rationed.** Anything that asks Windows a slow question goes through `Backend` (a job to the worker or the resolver thread, an answer in `Live` on a later frame). The driver is spoken to only by the agent thread in `splitdrv`. Nothing is queried, summed or cloned per frame that could be kept; background changes ask for a frame within a delay rather than at once (`docs/architecture.md`, "Frames"). Measure CPU in the real window before calling a change to drawing done.
4. **The driver is left the way it was found**, on every way out (quit, `--quit`, sign-out, an installer's request to close). Reset it before letting go of it; never unload it without a successful reset (that can crash Windows); set "ignore default routes" back where the agent cleared it. See `crates/splitdrv/src/agent.rs`.
5. **`unsafe` only in `splitdrv` and `winsys`,** each block with a `// SAFETY:` comment. Everything else forbids it. Non-test code does not panic. Files, command parameters and driver events are untrusted: check sizes and ranges before trusting them.
6. **One gesture, one undo step.** A typing run is `begin_gesture` … `commit_gesture`; Escape is `cancel_gesture`.
7. **Colours and sizes come from `theme::Tokens`.** No colour literal and no bare size outside `theme.rs`. A dimension of one widget's own drawing is a named, doc-commented `const` in its file. Icons are drawn at 16 or 24 points (their grid sizes) through `icons::paint`, which snaps them to whole multiples of a grid at every display scaling; any other size blurs them. A new icon comes in both grids (`assets/icons/` and `assets/icons/16/`), the same motif in each.
8. **Text goes through `tr("English text")`.** The English text is the key.
9. **Every control has a role and a name** in the accessibility tree, works by keyboard, and shows focus. The UI tests keep kittest's accessibility check on.
10. **Do not present partial or placeholder behaviour as success.** Say what is missing, in the UI and in CLI results.
11. **Tests earn their place.** Test logic with room for mistakes (formats, buffer layouts, adapter choice, commands) and bugs that were hard to find. Do not test wiring, defaults or library behaviour. Tests must not need the driver, administrator rights or a VPN; what needs them is checked by hand and written down in the pull request. One integration binary per crate.
12. **Every asset is our own or under a listed licence**, recorded in `ATTRIBUTION.md` in the same change. No GooseVPN, Mullvad or ArtCraft logo or wording. Count the Nucleo icons before adding one: at most 100 may be in a public repository.
13. **A driver update is its own change:** new files in `driver/`, the pinned checksum and version in `crates/splitdrv/src/service.rs`, `driver/README.md`, and an end-to-end test with a real VPN.

## Checks

```powershell
cargo xtask ci                                   # before calling work done
cargo deny check                                 # after changing dependencies (CI runs it too, and weekly)
cargo test -p <crate>                            # while working
cargo clippy -p <crate> --all-targets -- -D warnings
$env:GOOSESPLIT_SNAPSHOT_DIR = "shots"; cargo test -p goosesplit-ui-egui --test snapshot -- --ignored   # look at the window
cargo test -p goosesplit-winsys -- --ignored --nocapture                                                # live-system smoke tests
cargo test -p goosesplit-splitdrv -- --ignored                                                         # the installed driver is recognised (changes nothing)
```

Report what ran and what did not; a check that did not run is not a pass. Fix what a lint reports instead of silencing it.
