# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses [Semantic Versioning](https://semver.org/).

## [0.1.3] - 2026-12-27

### Fixed

- Hex payloads: `0x1 0x2` now means the bytes `01 02`. Single digits were joined across spaces into `12`, so one wrong byte was sent. Other groups with an odd number of digits (`1 2`, `de a d`) are refused.

## [0.1.2] - 2026-12-21

### Fixed

- `hwctl-core`: an alias whose target is empty, or only whitespace, now fails with a hint to fix `~/.hwctl/config.toml` instead of resolving to an empty selector.
- `hwctl-core`: bare kind selectors (`serial:`, `usb:`, `ble:`, `printer:`) and empty queries are rejected as invalid input.

## [0.1.1] - 2026-12-01

### Fixed

- `hwctl-printer`: normalize CUPS `lpstat -p` `"No destinations added"` responses to an empty printer list in `CupsSpooler::list_printers` (fixing `macos-latest` CI runs with no configured printers) and fall back to stdout when stderr is empty.
- Live hardware smoke tests (`hwctl-ble`, `hwctl-printer`, `hwctl-serial`, `hwctl-usb`): tolerate expected headless-runner `Backend`/`Unsupported` errors (such as missing `org.bluez` D-Bus on `ubuntu-latest`) while preserving strict assertions whenever hardware or daemons are present.

### Changed

- `.github/workflows/release.yml`: ensure `github-release` runs whenever `test` and `build` succeed (`!cancelled() && needs.test.result == 'success' && needs.build.result == 'success'`) so multi-OS binary archives are not blocked if `publish` / OIDC fails.

## [0.1.0] - 2026-11-28

### Added

- `hwctl` CLI binary and `hwctl mcp` stdio JSON-RPC 2.0 server (`crates/hwctl`), exposing `list`, `doctor`, `alias`, `serial`, `usb`, `ble`, `printer`, `flash`, and `label` commands and 27 MCP tools.
- `hwctl-core`: shared device models, canonical device selector and `~/.hwctl/config.toml` aliases, JSON output envelope (`--json` / `HWCTL_JSON=1`), sensor payload parser (`auto`, `json`, `kv`, `csv`, `lines`, `hex`), USB VID/PID and BLE GATT registries, and preview-first safety rails (`--apply` / `--confirm`).
- `hwctl-serial`: serial port discovery with board heuristics, bounded reads, gated write/query/reset (`dtr-rts`, `1200-touch`), external flasher orchestration (`esptool`, `avrdude`, `probe-rs`, `arduino-cli`, `dfu-util`, `stm32flash`, `bossac`, `picotool`), and built-in UF2 bootloader copy.
- `hwctl-usb`: pure-Rust `nusb` device enumeration, descriptor inspection, bus tree output, and gated endpoint/control transfers blocking HID, Hub, Audio, Network/Wireless, and tunnel adapters by default.
- `hwctl-ble`: `btleplug` adapter listing, bounded scans, GATT service/characteristic discovery, decoded sensor reads, bounded subscriptions, and gated characteristic writes.
- `hwctl-printer`: Win32 Print Spooler backend (with CUPS/`lp` fallback on non-Windows), `tcp://host:9100` and atomic `file://` transports, and ZPL II, TSPL, ESC/POS, and plain-text label composition.
- `skills/hwctl/SKILL.md` agent skill for hardware discovery, dry-run inspection, and safe execution.
