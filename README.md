# GooseSplit

Split tunneling for Windows: pick the apps whose traffic should go **around** your VPN, while everything else stays inside it. Built for [GooseVPN](https://goosevpn.com), whose Windows client has no split tunneling of its own; other VPNs can be selected by hand.

> **Unofficial.** GooseSplit is an independent open-source tool. It is not affiliated with, endorsed by or supported by GOOSE B.V. or Mullvad VPN AB.

![The GooseSplit window: a list of excluded apps with their status, and a side panel with details](docs/screenshot.png)

## What it does

- **Pick apps** from the list of running apps, by browsing for an `.exe`, by folder (every program in it, for game libraries), or from the installed Microsoft Store apps.
- **Child processes follow** their parent: exclude a launcher or a browser and everything it starts goes around the VPN too.
- **Profiles**: several named sets of rules, one active at a time. Each rule can be paused, and one main switch turns everything off.
- **See what happens**: per rule whether it is active and with how many processes, the open connections of excluded apps and which adapter they use, and a log.
- **Test connection** asks a public service for your address twice: from the app (inside the VPN) and from a helper program that is always excluded. Two different addresses prove the split works end to end.
- **Firewall check**: tells you which excluded programs Windows Firewall would block on your normal connection, and exactly which rule to create (see below).
- Runs in the **notification area**; can start with Windows without a UAC prompt (only the installed copy, see below).
- **Updates itself** from this project's releases, automatically or when you say so (see below).
- Everything is also available without the window: `goosesplit-cli`.

## How it works

GooseSplit does not touch packets. It uses Mullvad's open-source [split tunnel driver](https://github.com/mullvad/win-split-tunnel), unchanged and in the signed build Mullvad publishes (see [`driver/README.md`](driver/README.md)). For the programs on your list and their child processes the driver rewrites the local address of each new socket from the VPN adapter's to your physical adapter's. Windows then routes that connection through the physical adapter. The cost is paid once per connection, in the kernel; after that the traffic flows at full line speed with no detour through this app.

GooseSplit is the agent around the driver: it installs it, tells it which programs and which adapter addresses, and follows network changes.

One more thing is needed for GooseVPN's default protocol (IKEv2 through Windows' own VPN client): while such a connection is up, Windows ignores the default routes of every other adapter, so a socket bound to the physical adapter finds no way out. While apps are excluded, GooseSplit clears that flag on the physical adapter and sets it again when it stops.

Java and .NET programs (JDownloader, Minecraft launchers and many others) open one IPv6 socket for IPv4 and IPv6 alike. The driver moves such a "dual-stack" socket on its IPv6 layer, so GooseSplit always gives it IPv6 addresses: the adapters' own, or their IPv4 addresses in IPv6 form where they have none. Excluded programs therefore go around the VPN over IPv4.

## Requirements

- Windows 10 version 2004 or later, or Windows 11, 64-bit (x64).
- Administrator rights: the app controls a kernel driver.
- Not together with the Mullvad VPN app, Mozilla VPN or AmneziaVPN. They load the same driver, and two copies cannot run side by side.

## Install

Download from the [releases page](https://github.com/ZcarecroW/GooseSplit/releases):

- **`goosesplit-<version>-windows-x64.msi`**: installs to `Program Files\GooseSplit` with a Start menu entry. Its one page offers a desktop shortcut: ticked on a first install, kept as it was on an upgrade. For a silent install, `msiexec /i <msi> /qn DESKTOPSHORTCUT=1` (or `0`).
- **`goosesplit-<version>-windows-x64-portable.zip`**: unpack anywhere and run `goosesplit.exe`. The portable copy cannot start with Windows: the task for that runs with administrator rights, and in an ordinary folder any program could put another file in its place.

The files are **not code-signed**, so Windows SmartScreen warns on first start ("More info", then "Run anyway"). `SHA256SUMS.txt` in the release lists the checksums.

On first start the app offers to **install the driver**. It checks the driver file against a pinned SHA-256 before installing it and before each start of the driver, and loads nothing else. The driver can be removed again in Settings.

## Use

1. Connect GooseVPN as usual.
2. Start GooseSplit and add apps with the toolbar buttons.
3. Restart an app that was already running: connections that were open before the rule existed stay where they are until the app opens them again.
4. Use **Test connection** to check.

Closing the window hides it to the notification area; the rules keep working. Quit from the icon's menu or with File → Quit.

The window looks light or dark like Windows' own apps (Settings → Personalisation → Colours) and follows when that changes. The button beside the gear in the title bar, View, and Settings → Appearance fix it to light or dark instead. Text and icons stay sharp at every display scaling.

### Windows Firewall and Windows Firewall Control

An excluded app leaves through your normal network adapter. Windows Firewall therefore judges it by the rules for *that* network's profile (Public, Private or Domain), which can differ from the VPN connection's. If you block outbound connections by default, as the stricter modes of Windows Firewall Control do, an excluded app needs an **outbound allow rule that covers that profile**.

The **Firewall** tab reads your firewall rules and lists the excluded programs that would be blocked, each with a button that copies its full path. For each one, create a rule in Windows Firewall Control: Rules Panel → new rule → Program = the path, Direction = Outbound, Action = Allow, Location = the profile shown (or All).

For **Test connection** itself, two of GooseSplit's own programs need to reach the internet on port 80 (`icanhazip.com`, `checkip.amazonaws.com` or `api.ipify.org`): `goosesplit.exe` through the VPN and `goosesplit-probe.exe` through the direct connection. For **updates**, `goosesplit.exe` needs HTTPS (port 443) to `api.github.com`, `github.com` and GitHub's file host `release-assets.githubusercontent.com`.

Block rules that cover only part of a program's traffic (one port, UDP only, VPN connections only) are not reported.

GooseSplit never creates, changes or deletes firewall rules. The driver's own filters live in the Windows Filtering Platform, are not Windows Firewall rules, and only *permit softly*: any firewall's block still wins.

### Updates

Settings → **Updates** offers three ways:

- **Install new versions automatically**: GooseSplit downloads a new version as soon as it sees one and installs it while the window is hidden. The app closes, Windows Installer replaces it, and it starts again the way it was (hidden or with its window). Split tunneling pauses for those few seconds.
- **Tell me about new versions** (the default): a bar at the top of the window offers *Install*, *What's new* and *Not now*.
- **Do not look for new versions.** Help → **Check for updates** still asks when you want.

GooseSplit asks GitHub a minute after it starts and then every 12 hours, or half an hour after a try that failed. Only a copy installed with the MSI updates itself; the portable copy tells you about a new version, and you download it.

What an update is trusted on: the installer comes over HTTPS from this repository's releases, must match the SHA-256 in the release's `SHA256SUMS.txt`, and is kept in `Program Files\GooseSplit\updates`, where only administrators can write, until Windows Installer runs it. The files are not code-signed. An update is exactly as trustworthy as a manual download from the releases page.

### Command line

```powershell
goosesplit-cli commands                  # every configuration command with its parameters
goosesplit-cli show                      # profiles, rules, settings
goosesplit-cli do rule.add --params '{"kind":"exe","target":"C:\\Games\\game.exe"}'
goosesplit-cli adapters                  # which adapter is the VPN, which the direct one
goosesplit-cli driver status|install|remove
goosesplit-cli run                       # apply the configuration without the window (elevated)
goosesplit --quit                        # ask the running app to close in an orderly way
```

The desktop app picks up configuration changes made by the CLI within a few seconds, also while it sits in the notification area. `goosesplit-cli run` and the desktop app cannot run at the same time. `run` handles program rules only; folder and Store-app rules are resolved by the desktop app.

`do` refuses parameters that are not a JSON object and names the command does not know; `commands` lists them. Paths in rules must be complete (`C:\Games\game.exe`, not `game.exe`).

`run` stops in an orderly way on Enter, on Ctrl+C or when its console window is closed. Started without an input stream (by a service or a script with no input) it cannot read Enter and runs until Ctrl+C or `--seconds`: use `--seconds` there. It exits with 1 when the driver was not usable at the end, for example because it is not installed or another program uses it. `driver install` and `driver remove` wait for the result and report it.

## What you should know

- **A folder rule looks for new programs every minute**, less often where that takes long (a folder with very many files, a slow network drive), but at least every ten minutes.
- **A folder rule looks 16 folders deep and takes at most 2000 programs.** A folder with more is marked in the list; use rules for the folders inside it.

- **Any program that binds to the physical adapter on purpose can leave the VPN** while apps are excluded on a Windows VPN client connection, not only the apps on your list. This follows from clearing the "ignore default routes" flag described above. Ordinary programs do not do this.
- **DNS lookups of excluded apps still go through the VPN's DNS server.** Windows resolves names in a shared service, not in the app. An app with its own DNS-over-HTTPS (most browsers) resolves directly. An app that asks a DNS server itself on port 53 gets no answer: GooseVPN blocks port 53 outside the VPN.
- **IPv6**: GooseVPN does not tunnel IPv6 at all, with or without GooseSplit. Excluded apps go around the VPN over IPv4 only.
- **Excluded apps cannot reach `localhost` over UDP unless they bind explicitly, and multicast reception can break.** These are [limits of the driver](https://github.com/mullvad/win-split-tunnel#limitations).
- **If GooseSplit is killed** instead of closed, the driver keeps excluding with the last known addresses until the next start or a reboot. The next orderly exit restores everything. Signing out, shutting down and installers that ask the app to close are orderly exits: the app releases the driver first.
- **Tested** with GooseVPN 5.0.0.9 over IKEv2 on Windows 11 (x64), with programs using IPv4 sockets (curl) and dual-stack sockets (Java: JDownloader's runtime, TCP and UDP), including installing, upgrading over the running app and uninstalling with the MSI. GooseVPN's OpenVPN mode and other VPNs are detected but have not been tested; whether GooseVPN's kill switch ever blocks excluded apps has not been tested under every setting.

## Build

Rust 1.95 or later with the MSVC toolchain.

```powershell
cargo xtask ci                           # format, layering, lints, tests
cargo build --release
packaging\windows\package.ps1            # dist\ with the portable zip and, if WiX 5 is installed, the MSI
```

The desktop app asks for administrator rights through its manifest, so start it from an elevated prompt during development. `docs/architecture.md` describes the crates.

## Licence and credits

GooseSplit is free software under the **GNU General Public License, version 3 or later** ([`LICENSE`](LICENSE)). It comes without any warranty.

- The split tunnel driver is © Mullvad VPN AB, licensed GPL-3.0-or-later or MPL-2.0, and shipped unmodified. `crates/splitdrv/src/driver.rs` follows the structure of Mullvad's own agent in `talpid-core` (GPL-3.0-or-later).
- The interface icons are from [Nucleo](https://nucleoapp.com) and are **not** covered by the GPL: they are used under the Nucleo licence and may not be extracted and redistributed as icons.
- The window draws its text in Windows' own Segoe UI and Consolas, read from the system at run time; they are not part of GooseSplit.
- The window follows the look and architecture of the ArtCraft suite's apps (egui, a layered workspace, every action a command); none of their code or brand is used.

Details: [`ATTRIBUTION.md`](ATTRIBUTION.md).
