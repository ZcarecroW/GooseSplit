# Architecture

GooseSplit has three jobs: remember which apps the user wants outside the VPN, keep a kernel driver in step with that list and with the network, and show what is going on. Each job lives in its own layer.

## Layers

| Layer | Crate | Holds | May use |
|---|---|---|---|
| L0 | `core` | The configuration: profiles, rules, settings. The versioned, bounded file format | serde, thiserror |
| L1 | `engine` | `Session` (configuration, selection, snapshot undo) and the command catalog | L0 |
| L1 | `splitdrv` | The driver agent: service install, device IOCTLs, adapter discovery, the agent thread | Windows APIs |
| L1 | `winsys` | Read-only views of Windows: running apps, Store apps, icons, firewall rules, connections, autostart, the connection probe | L0, Windows APIs |
| L2 | `ui-egui` | The window, and `Controller` + `Backend`, the app without a window | L0–L1, egui |
| top | `goosesplit`, `goosesplit-cli`, `goosesplit-probe`, `xtask` | Binaries | anything |

`cargo xtask layers` enforces that a crate depends only on strictly lower layers and that nothing below `ui-egui` uses egui, eframe, winit or rfd. `unsafe` is allowed only in `splitdrv` and `winsys`.

## How an excluded app's traffic leaves the VPN

```text
 app.exe ── socket() / connect() ──► Windows TCP/IP
                                        │   WFP: ALE bind-redirect / connect-redirect
                                        ▼
                         mullvad-split-tunnel.sys (kernel)
                 "is this process on the list, or a child of one?"
                    yes: local address := physical adapter's address
                                        │
                                        ▼
           Windows picks the route by source address: the physical adapter
```

The driver decides once per socket. No packet passes through GooseSplit, so there is no per-packet cost and nothing to slow a connection down.

The driver needs to be told three things, and told again when they change:

1. **Every running process with its parent** (once, when the agent attaches). From then on the driver follows process creation itself and passes the "excluded" mark from parent to child.
2. **Which programs** to exclude, as NT device paths (`\Device\HarddiskVolume4\…`).
3. **The addresses** of the tunnel adapter and of the adapter that reaches the internet directly.

`splitdrv::agent` is one thread that owns the open device and does exactly this. It wakes on a new plan, on a network change notification from Windows, on a driver event, and every few seconds as a safety net. It publishes a `Status` (driver state, the two adapters, the excluded processes, a log) that the window and the CLI read.

### The default-route flag

GooseVPN's default protocol is IKEv2 through Windows' own VPN client. While such a connection is up with "use default gateway on remote network", Windows sets *ignore default routes* on every other adapter. A socket bound to the physical adapter then has no route to the internet, and redirecting sockets there achieves nothing.

So while at least one program is excluded and a tunnel is up, the agent clears the flag on the direct adapter (`net::set_default_routes_ignored`) and remembers that it did. When nothing is excluded any more, or on shutdown, it sets the flag again, but only while a tunnel is still up: without one, Windows has cleared the flag itself and setting it would cut the adapter off. If a previous run was killed and left the flag cleared, the next run takes it over when a Windows VPN connection with a default route is up, and restores it on its way out.

The side effect is documented in the README: with the flag cleared, any program that binds to the physical adapter on purpose can leave the VPN.

### Leaving things as they were

- Shutdown resets the driver (filters removed, process list forgotten) before the device handle is closed. That holds for every way out: quitting, `--quit`, and Windows asking the app to end (sign-out, shutdown, or the Restart Manager on behalf of an installer). The last one arrives as `WM_ENDSESSION`, or `WM_CLOSE` on the hidden window; `winsys::window::Window::on_end_request` catches both, because a hidden window draws no frames and an app that ignores the Restart Manager gets its helper windows closed and loses its notification-area icon. Without the agent nobody would update the addresses, so the driver must not stay engaged.
- The driver is never unloaded without a successful reset: an initialized driver that is unloaded leaves callbacks registered and can crash Windows.
- The driver's filters go into two Windows Filtering Platform sublayers the agent creates. They are soft permits and blocks for excluded apps only, so Windows Firewall and any other firewall keep the last word.

## The configuration and its commands

The configuration is one JSON file (`%APPDATA%\GooseSplit\config.gsplit`): profiles of rules, one active profile, a main switch, settings. A rule is a program path, a folder, or a Store app's package family name.

Every change is a command in `engine::commands` with a stable dotted id (`rule.add`, `profile.activate`, `split.setEnabled`). The window's buttons and menus, the notification-area menu and `goosesplit-cli do <id>` all run the same commands, and undo belongs to the engine. The engine knows nothing about Windows: it only says which rules are effective.

Turning rules into programs is `winsys::resolve`: a program rule is its path, a folder rule is every `.exe` under the folder, a Store-app rule is every `.exe` of the package where it is installed today. The worker resolves again every minute, because a game update adds programs.

## The window

```text
 App (egui frame)            Controller (no egui)                Backend
 ┌──────────────────┐  run   ┌──────────────────────┐  jobs    ┌───────────────────────┐
 │ rules, dock,     │ ─────► │ Session + config file │ ───────► │ worker thread: resolve,│
 │ dialogs, menus   │ ◄───── │ Live (what was seen)  │ ◄─────── │ apps, firewall, icons  │
 └──────────────────┘  read  └──────────────────────┘ answers  │ Agent ──► driver       │
        ▲                              ▲                        └───────────────────────┘
        │ frames                       │ direct calls
   the visible window        notification-area menu, timer
```

- `Controller` is the whole app except its pixels. It is shared behind a mutex because a hidden window draws no frames: the notification-area menu and a small timer act on the controller directly, so "turn split tunneling off" and a configuration changed by the CLI work while the window is hidden.
- `Backend` keeps the frame from blocking. Requests are jobs for one worker thread; answers land in `Live` on a later frame. A headless backend answers nothing: the UI tests and the offscreen renderer use it and fill `Live` by hand.
- Panels read the controller and change things only through `controller.run(id, params)`.
- Colours and sizes come from `theme::Tokens` (the ArtCraft suite's values); the controls are drawn in `widgets.rs`.

## The connection test

`goosesplit-probe.exe` asks an IP echo service for the public address through an unbound socket. The backend keeps this helper on the driver's list at all times. "Test connection" compares the helper's answer with the answer the app itself gets: the app is not excluded, the helper is. Two different addresses prove that the driver redirects, that the direct adapter has a route, and that no firewall is in the way.

## What is not automated

The driver, administrator rights and a VPN connection cannot be part of `cargo test`. These are checked by hand, with a real VPN, before a release:

- an excluded program gets the direct address, a normal one the VPN's, over HTTP and HTTPS;
- child processes of an excluded program are excluded;
- quitting (window, notification area, `--quit`) leaves the driver reset and the route flag restored; so does the first orderly exit after a hard kill;
- `--minimized` starts hidden; a second start shows the window;
- "Start with Windows" creates and removes the scheduled task;
- the MSI installs, upgrades over the running (hidden) app within seconds and without asking for a restart, keeping driver and rules, and uninstalls leaving nothing but the configuration file. `RmShutdown` from the Restart Manager API on the app's exe must return 0.
