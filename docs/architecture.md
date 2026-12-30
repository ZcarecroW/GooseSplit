# Architecture

GooseSplit has three jobs: remember which apps the user wants outside the VPN, keep a kernel driver in step with that list and with the network, and show what is going on. Each job lives in its own layer.

## Layers

| Layer | Crate | Holds | May use |
|---|---|---|---|
| L0 | `core` | The configuration: profiles, rules, settings. The versioned, bounded file format | serde, thiserror |
| L1 | `engine` | `Session` (configuration, selection, snapshot undo) and the command catalog | L0 |
| L1 | `splitdrv` | The driver agent: service install, device IOCTLs, adapter discovery, the agent thread | Windows APIs |
| L1 | `winsys` | Views of Windows: running apps, Store apps, icons, fonts, firewall rules, connections; and the few things it changes: autostart, the update (HTTPS through WinHTTP, download, the hand-over to Windows Installer), the connection probe | L0, Windows APIs |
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

### Dual-stack sockets

Java and .NET programs open one IPv6 socket for both families and reach IPv4 servers through it (`::ffff:a.b.c.d`). Windows asks the driver about such a connection on the IPv6 *connect-redirect* layer, but authorises it on the IPv4 layer. The driver only puts filters on the IPv6 layers when it has IPv6 addresses. Without them, a dual-stack connection is never moved, stays on the tunnel, and the driver's own "no tunnel traffic for excluded apps" filter refuses it: the program sees `WSAEACCES` ("permission denied") and gets no connection at all. JDownloader showed this.

So `net::driver_addresses` always fills the IPv6 slots: the direct adapter gets its IPv4 address in IPv6 form, the tunnel its own IPv6 address or its IPv4 address in IPv6 form. A dual-stack socket is then moved to `::ffff:<direct IPv4>` and leaves through the direct adapter. The price: native IPv6 from excluded programs fails, and they fall back to IPv4.

`splitdrv::agent` is one thread that owns the open device and does exactly this. It wakes on a new plan, on a network change notification from Windows, on a driver event, and every few seconds as a safety net. It publishes a `Status` (driver state, the two adapters, the excluded processes, a log) that the window and the CLI read.

The log keeps 500 lines. Programs started by an excluded one are details (`LogLevel::Detail`): a full log drops them first (so a reader goes by `LogLine::number`), and they are not written to the log file, because a build in an excluded terminal starts hundreds a minute.

Requests for a pass that arrive together (a VPN that connects is reported many times over) are answered by one pass, and a pass that finds nothing new does not wake the window. The programs' device paths are looked up when the plan changes, when the user asks, and once a minute, not on every pass: each lookup opens the program's file.

### The default-route flag

GooseVPN's default protocol is IKEv2 through Windows' own VPN client. While such a connection is up with "use default gateway on remote network", Windows sets *ignore default routes* on every other adapter. A socket bound to the physical adapter then has no route to the internet, and redirecting sockets there achieves nothing.

So while at least one program is excluded and a tunnel is up, the agent clears the flag on the direct adapter (`net::set_default_routes_ignored`) and remembers that it did. When nothing is excluded any more, or on shutdown, it sets the flag again, but only while the VPN connection the flag was set for is still up, whichever adapter is selected as the tunnel: after that Windows has cleared the flag itself, and setting it would cut the adapter off, even if another VPN (Tailscale, WireGuard) is still up. The IPv6 flag is touched only when the driver was given a real IPv6 address of the direct adapter; dual-stack sockets moved to `::ffff:<IPv4>` use the IPv4 routes. If a previous run was killed and left the flag cleared, the next run takes it over when a Windows VPN connection with a default route is up, and restores it on its way out.

The side effect is documented in the README: with the flag cleared, any program that binds to the physical adapter on purpose can leave the VPN.

### Leaving things as they were

- Shutdown resets the driver (filters removed, process list forgotten) before the device handle is closed. That holds for every way out: quitting, `--quit`, and Windows asking the app to end (sign-out, shutdown, or the Restart Manager on behalf of an installer). The last one arrives as `WM_ENDSESSION`, or `WM_CLOSE` on the hidden window; `winsys::window::Window::on_end_request` catches both, because a hidden window draws no frames and an app that ignores the Restart Manager gets its helper windows closed and loses its notification-area icon. Without the agent nobody would update the addresses, so the driver must not stay engaged. The reset does not depend on the controller: when a file dialog keeps it locked, or a panic in a frame ended the window, the app resets the driver through the agent directly. The driver is reset before the configuration is saved, because Windows may end the process at any moment.
- The driver is never unloaded without a successful reset: an initialized driver that is unloaded crashes Windows on purpose (`KeBugCheckEx` in its unload routine). So "Remove driver" opens a device that this run never attached to and resets it first (`driver::reset_before_unload`); if that fails, the driver stays.
- The driver file is checked against the pinned checksum before each start of the service, and a missing or different copy in `System32\drivers` is replaced by the shipped one. A driver that is already running is not unloaded for that: after an app update that brings another driver, the agent logs a warning and the new driver is used after the next restart of Windows.
- The driver's filters go into two Windows Filtering Platform sublayers the agent creates. They are soft permits and blocks for excluded apps only, so Windows Firewall and any other firewall keep the last word.

## The configuration and its commands

The configuration is one JSON file (`%APPDATA%\GooseSplit\config.gsplit`): profiles of rules, one active profile, a main switch, settings. A rule is a program path, a folder, or a Store app's package family name. Paths must be complete: a relative one would name something else in every process.

Every change is a command in `engine::commands` with a stable dotted id (`rule.add`, `profile.activate`, `split.setEnabled`). The window's buttons and menus, the notification-area menu and `goosesplit-cli do <id>` all run the same commands, and undo belongs to the engine. Parameters are a JSON object or nothing: a name the command does not know is refused, so a misspelt one never runs the command with its defaults. The engine knows nothing about Windows: it only says which rules are effective.

Turning rules into programs is `winsys::resolve`: a program rule is its path, a folder rule is every `.exe` under the folder, a Store-app rule is every `.exe` of the package where it is installed today. A thread of its own (`backend::resolver`) does this after every change and again every minute, because a game update adds programs; it shares nothing with the worker, so a list of Store apps or a screenful of icons never delays a change. Each rule has its own turn (`backend::Finder`): a change searches only what is new, and a search that took long is repeated less often, after 200 times as long as it took and ten minutes at the latest (what was not there at all is looked for again after a minute). A folder with 150 000 files takes 1.7 s; searched every minute, also with the window hidden, that was 3 % of a core. A folder search has limits (depth, number of programs), and a rule that hit one, or met a folder it could not read, says so instead of pretending to be complete. A path that is not absolute stands for no programs.

Paused rules are resolved too, for the window, but their programs are left out of the driver's plan (`backend::programs`). `backend::Planner` keeps plans in the order of the user's changes. What a change takes out goes to the driver at once, without waiting for a folder search: switching off, and the last plan less the programs of a rule that was paused, removed or left behind in another profile. What a change adds waits for the search, and a search that ends after a newer change is dropped.

The app and the CLI write the same file, so the app never writes blindly (`Controller::save`): only when something was changed here, and only if the file is still as the app last saw it. Before every command it looks at the file and builds on what is there; if a change cannot be built upon (a typing run that was open meanwhile), the file wins and the user is told. A save that failed is tried again every two seconds and once more on the way out. A configuration file that cannot be opened (held by a backup, forbidden) is never written over: the controller runs without rules, says so, and loads the file as soon as it can be read. A file found damaged at the start is moved aside to a free name; one that is damaged while the app runs stays where it is, because the user may have it open in an editor, and nothing is saved until it is repaired or removed.

## The window

```text
 App (egui frame)            Controller (no egui)                Backend
 ┌──────────────────┐  run   ┌──────────────────────┐  jobs    ┌───────────────────────┐
 │ rules, dock,     │ ─────► │ Session + config file │ ───────► │ resolver thread: rules │
 │ dialogs, menus   │ ◄───── │ Live (what was seen)  │ ◄─────── │ worker: apps, icons ...│
 └──────────────────┘  read  └──────────────────────┘ answers  │ Agent ──► driver       │
        ▲                              ▲                        └───────────────────────┘
        │ frames                       │ direct calls
   the visible window        notification-area menu, timer
```

- `Controller` is the whole app except its pixels. It is shared behind a mutex because a hidden window cannot be relied on to draw frames (eframe draws one when a repaint is asked for): the notification-area menu and a small timer act on the controller directly, so "turn split tunneling off" and a configuration changed by the CLI work while the window is hidden.
- `Backend` keeps the frame from blocking. Rules go to the resolver thread, every other request is a job for one worker thread; answers land in `Live` on a later frame. A headless backend answers nothing: the UI tests and the offscreen renderer use it and fill `Live` by hand.
- Panels read the controller and change things only through `controller.run(id, params)`.
- Colours and sizes come from `theme::Tokens` (the ArtCraft suite's values); the controls are drawn in `widgets.rs`.
- The app hides only when its notification-area icon is really there (`Tray::is_there`; adding it can fail while Explorer is busy at sign-in). Otherwise the window is minimized to the taskbar; a start in the notification area then tries again every second, because the icon appears by itself once Explorer's taskbar is there.

### Frames

The window draws only when something changed, and never more than it must:

- Frames start at most every 8.3 ms (`app::MIN_FRAME`). egui's hover fades ask for the next frame at once and rely on vsync to wait, which does not hold on Windows for a covered window or with some drivers; uncapped, an egui app was measured at ~1000 frames a second.
- A change of the driver's status asks for a frame within 250 ms (`backend::STATUS_REPAINT_AFTER`), so changes in that time share one. Every program that starts or ends around the VPN is such a change: with a rule for a terminal or an IDE that is dozens a second during a build, and one frame each kept the window drawing all the time (2 % of a core, 5-12 frames a second, against 0.2 % and about one now). Answers to the user's own requests are drawn at once.
- A window hidden in the notification area asks for no frames: no heartbeat, no connection list. eframe draws a hidden window like any other when a frame is asked for. Messages raised meanwhile wait in the controller (at most five) and appear when the window is opened. The upkeep thread asks for a single frame when the main switch has changed, because the notification-area menu's check mark is set in a frame.
- Which processes belong to which rule is worked out once per change (`Live::match_processes`), not per frame and row. Paths are compared by `target_key`: the driver reports them in lower case, umlauts too.
- `GOOSESPLIT_FRAME_STATS=1` logs every five seconds how many frames were drawn and how long their work took, and each frame that took more than 50 ms. The first frame logs how long the start took (about 0.2 s; a freshly installed exe is slower on its first start while Windows Defender scans it).

Measured on the installed 0.1.4 with three rules, in the real window: idle 0 %, the pointer resting on a button 1.2 %, partly off-screen 0-0.3 % of one core; 85 MB working set. On the installed 0.1.7 with a VPN: idle 0 %, and 300 programs started around the VPN within four seconds cost 0.1 s of CPU time in all.

The work of one frame without the graphics driver (release build, 1180 × 720, the pointer moving): 0.3-0.5 ms with a handful of rules; with 60 rules, three folders of 2000 programs, 250 processes and a full log 0.8 ms, and 2.2 ms with the Log tab open.

### Typing

The rule name field keeps its own text only while it has focus, and otherwise shows the rule's name as it is (after undo, a change by the CLI, another rule selected). Typing is saved as it happens, as one undo step: the run ends when the field no longer has focus, however that happened (a click elsewhere, a tab switch that stops drawing the field, hiding the window). Ending it only on egui's `lost_focus` left it open when the field simply stopped being drawn: nothing was saved, and the next Escape took the new name back. Any other command ends the run first (`Controller::run`), so a switch flipped while the field has focus takes effect at once and Escape does not flip it back; so does quitting.

## The firewall report

The controller asks for the report on its own whenever the programs in effect or the direct adapter change (`Controller::upkeep_firewall`), because the warning about blocked programs must not depend on the Firewall tab having been opened. While programs are blocked it asks again every 30 seconds, so that the warning goes away once the user has made the rule. All this only while the window is visible. A block rule counts only if it really stops the program (`AppReport::blocks_on`): it must cover LAN or wireless adapters and all traffic, or all of TCP. A rule against QUIC or for VPN connections only is not reported.

## The connection test

`goosesplit-probe.exe` asks an IP echo service for the public address through an unbound socket. The backend keeps this helper on the driver's list at all times. "Test connection" compares the helper's answer with the answer the app itself gets: the app is not excluded, the helper is. Two different addresses prove that the driver redirects, that the direct adapter has a route, and that no firewall is in the way.

## Updates

`winsys::update` asks GitHub for the newest release (`/releases/latest`, which never names a draft or pre-release), takes it only if it carries `goosesplit-<version>-windows-x64.msi` and `SHA256SUMS.txt` at this repository's download addresses, downloads the MSI through WinHTTP (Windows' certificate checks and proxy settings, no TLS library of our own) and checks it against the checksum list. The installer is written to `Program Files\GooseSplit\updates`, where only administrators can write, because an elevated process will run it.

The hand-over:

```text
 app (elevated)                      update helper (copy of goosesplit.exe)        Windows Installer
 ──────────────                      ──────────────────────────────────────        ─────────────────
 copies itself to updates\, starts ─► waits until the app's instance is free
 closes (resets the driver)           runs msiexec /i … /qn /norestart ──────────► replaces the files
                                      starts goosesplit.exe --after-update <code> [--minimized]
 new app: says how it went, deletes the downloaded files
```

The MSI removes the old version inside its own transaction (`MajorUpgrade Schedule="afterInstallInitialize"`), so a failed upgrade puts the old version back, and that one is started with the installer's code and says so. If there is no app to start, the helper shows a message itself.

The definition of the logon task is written to the same `updates` folder, not to the user's temporary folder: `schtasks` opens it again by its path, and a program without administrator rights could redirect a path it controls.

`Controller::upkeep_updates` decides when: a check a minute after the start and every 12 hours, or 30 minutes after a check that failed; with "install automatically" a download at once and the installation while the window is hidden; otherwise only what the user clicks. Nothing asks for frames while the window is hidden, so the upkeep thread closes it the way Windows does at sign-out (`Window::close`, then `on_end_request`). After a failed installation the automatic mode waits for the user until the next start, so a broken installer is not run again and again. Only a copy installed with the MSI (in `Program Files\GooseSplit`) updates itself.

## Text and icons

Text is drawn in Windows' own Segoe UI and Consolas (`winsys::fonts`), which carry hinting instructions, with egui's hinting on and every glyph on a whole pixel. Each icon exists twice, drawn for a 24-pixel grid (Nucleo Core) and a 16-pixel grid (Nucleo Classic). The SVGs are rasterised at run time, but being vector art does not make them sharp: a line icon scaled by anything but a whole number smears its strokes across two pixels. So `icons.rs` draws an icon at the whole multiple of 16 or 24 pixels nearest to its true size (16 points are 16 pixels at 100 %, 16 at 125 %, 24 at 150 %, 24 at 175 %, 32 at 200 %; at most a fifth off), rasterises the grid that fits, at exactly that size, and paints it on whole pixels. Icon sizes in `theme.rs` are grid sizes. Program icons are bitmaps from Windows, asked for at their exact pixel size.

The appearance is a window preference (`UiState::appearance`): like Windows (the default), light or dark. "Like Windows" reads the app mode eframe reports and follows a change while the app runs.

## What is not automated

The driver, administrator rights and a VPN connection cannot be part of `cargo test`. These are checked by hand, with a real VPN, before a release:

- an excluded program gets the direct address, a normal one the VPN's, over HTTP and HTTPS, with IPv4 sockets (curl) and dual-stack sockets (a Java program: `java T.java` from a JDK connecting with `new Socket()`);
- an update from the previous release: the app downloads, closes, Windows Installer runs and the new version starts with a notice;
- an upgrade that fails (a test MSI with a failing deferred action): the previous version is back, starts and shows the notice;
- signing out, or an upgrade, while a file dialog is open leaves the driver reset;
- with the service stopped, a deleted or changed `System32\drivers\goosesplit-mullvad-split-tunnel.sys` is repaired at the next start of the app;
- with a second VPN (Tailscale) up, disconnecting GooseVPN and then quitting leaves "ignore default routes" cleared on the physical adapter (`Get-NetIPInterface | select InterfaceAlias, AddressFamily, IgnoreDefaultRoutes`);
- the MSI installed from a standard account with an administrator's password creates the ticked desktop shortcut;
- child processes of an excluded program are excluded;
- the comparison needs an ordinary program too: whatever is started from an excluded terminal (or an excluded Claude app) goes around the VPN itself. `Invoke-CimMethod Win32_Process -MethodName Create` starts one that is not a child of the terminal;
- quitting (window, notification area, `--quit`) leaves the driver reset and the route flag restored; so does the first orderly exit after a hard kill;
- `--minimized` starts hidden; a second start shows the window, and says so when the app runs in another user's session;
- "Start with Windows" creates and removes the scheduled task; a copy outside Program Files does not offer it (`autostart::is_protected`: the task runs with administrator rights);
- "Remove driver" right after a start without a VPN, and after a hard kill;
- a paused rule's program uses the VPN again after it reconnects;
- the MSI installs, upgrades over the running (hidden) app within seconds and without asking for a restart, keeping driver and rules, and uninstalls leaving nothing but the configuration file. `RmShutdown` from the Restart Manager API on the app's exe must return 0.
- the MSI's page: the desktop shortcut box is ticked on a first install and unticked on an upgrade from a version without a shortcut; ticked, it creates the shortcut on the public desktop and the marker `HKLM\Software\GooseSplit\DesktopShortcut`; a silent upgrade keeps it, `DESKTOPSHORTCUT=0` removes it. With the app running, an upgrade with the page shows Windows' "files in use" page, whose default (close the app) is right. Windows Installer's buttons and checkboxes are Win32 controls: `BM_GETCHECK` reads a box, a posted `BM_CLICK` presses a control.
- performance in the real window with `GOOSESPLIT_FRAME_STATS=1`: idle, the pointer on a button, partly off-screen, during a build in an excluded terminal (see "Frames").
