# Roadmap

Current focus (2026-11): a first release that works reliably with GooseVPN over IKEv2.

## Next

- Test and document GooseVPN's OpenVPN mode and other VPN clients (WireGuard, OpenVPN GUI).
- Windows on ARM (the driver exists for arm64; the app is untested there).
- Resolve folder and Store-app rules in `goosesplit-cli run` as the desktop app does.
- A control channel into the running app, so scripts can drive it without editing the configuration file.
- Code signing for the executables and the installer, and a signature on updates that does not depend on the GitHub account alone.
- Native IPv6 for excluded apps where both the tunnel and the direct connection have it (they go around the VPN over IPv4 today; see `docs/architecture.md`, "Dual-stack sockets").

## Not planned

- A kernel driver of our own: Windows only loads drivers Microsoft signed for a registered company.
- The inverse mode ("only these apps use the VPN"): the driver excludes, it does not include.
- Moving connections that are already open: the driver redirects when a socket is created.
