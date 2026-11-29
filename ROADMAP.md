# Roadmap

Current focus (2026-11): a first release that works reliably with GooseVPN over IKEv2.

## Next

- Test and document GooseVPN's OpenVPN mode and other VPN clients (WireGuard, OpenVPN GUI).
- Windows on ARM (the driver exists for arm64; the app is untested there).
- Ship the Inter typeface the design calls for (the app draws in egui's bundled face today).
- Resolve folder and Store-app rules in `goosesplit-cli run` as the desktop app does.
- A control channel into the running app, so scripts can drive it without editing the configuration file.
- Code signing for the executables and the installer.

## Not planned

- A kernel driver of our own: Windows only loads drivers Microsoft signed for a registered company.
- The inverse mode ("only these apps use the VPN"): the driver excludes, it does not include.
- Moving connections that are already open: the driver redirects when a socket is created.
