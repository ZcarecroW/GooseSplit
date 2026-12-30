# The split tunnel driver

This folder holds Mullvad's split tunnel driver for Windows, **unmodified**, in the signed build Mullvad VPN AB publishes for its own app. GooseSplit installs it as a kernel service and talks to it; it contains no driver code of its own.

| | |
|---|---|
| Driver | `mullvad-split-tunnel.sys` |
| Version | 1.3.1.0 (driver date 2026-12-04), x64 |
| Source code | <https://github.com/mullvad/win-split-tunnel> |
| Binary taken from | <https://github.com/mullvad/mullvadvpn-app-binaries>, commit `123905c561566a4da4610a1e04f2380fe55c5afa`, folder `x86_64-pc-windows-msvc/split-tunnel/` |
| Signed by | Mullvad VPN AB (the signature is part of the file; Windows checks it when the driver loads) |
| Copyright | © Mullvad VPN AB |
| Licence | GPL-3.0-or-later ([`LICENSE-GPL.md`](LICENSE-GPL.md)) or MPL-2.0 ([`LICENSE-MPL.txt`](LICENSE-MPL.txt)), at your option |

## Checksums (SHA-256)

```text
b5c6d9a1c5b467dd82cb4fdb78aaa5314cb8df945088b4457d95d14c03061654  x64/mullvad-split-tunnel.sys
e66e76ca48b8ff83e466c31504d8d310c49b7790676d12b6d4d7cc2eeaf0a2ba  x64/mullvad-split-tunnel.cat
03f2d717ce829cad5a322f178b52ecd71587df35a42434b25aa67ba481f5c6a9  x64/mullvad-split-tunnel.inf
```

GooseSplit refuses to install or start a `.sys` file whose checksum differs from the one above: the value is compiled into the app (`crates/splitdrv/src/service.rs`, `DRIVER_SHA256`). Updating the driver therefore means replacing the files here, updating the checksum and the version there, and testing again. On a PC where the driver is already installed, the new file replaces the old one the next time the driver is started, which is after a restart of Windows if it is running.

Only the `.sys` file is installed. It is copied to `%SystemRoot%\System32\drivers\goosesplit-mullvad-split-tunnel.sys` and registered as the demand-start kernel service `goosesplit-split-tunnel`. The `.cat` and `.inf` files are kept here for completeness.

## Why not a driver of our own

Windows loads only kernel drivers that Microsoft has signed, which requires a registered company with an extended-validation certificate. Mullvad's driver is open source, does exactly what is needed, and is used the same way by other VPN clients (Mozilla VPN, AmneziaVPN).

The price: the driver has one fixed device name, so GooseSplit cannot run while one of those products has it loaded.
