# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-11-28

### Added

- `hwctl` CLI binary and `hwctl mcp` stdio JSON-RPC 2.0 server (`crates/hwctl`), exposing `list`, `doctor`, `alias`, `serial`, `usb`, `ble`, `printer`, `flash`, and `label` commands and 27 MCP tools.
- `hwctl-core`: shared device models, canonical device selector and `~/.hwctl/config.toml` aliases, JSON output envelope (`--json` / `HWCTL_JSON=1`), sensor payload parser (`auto`, `json`, `kv`, `csv`, `lines`, `hex`), USB VID/PID and BLE GATT registries, and preview-first safety rails (`--apply` / `--confirm`).
- `hwctl-serial`: serial port discovery with board heuristics, bounded reads, gated write/query/reset (`dtr-rts`, `1200-touch`), external flasher orchestration (`esptool`, `avrdude`, `probe-rs`, `arduino-cli`, `dfu-util`, `stm32flash`, `bossac`, `picotool`), and built-in UF2 bootloader copy.
- `hwctl-usb`: pure-Rust `nusb` device enumeration, descriptor inspection, bus tree output, and gated endpoint/control transfers blocking HID, Hub, Audio, Network/Wireless, and tunnel adapters by default.
- `hwctl-ble`: `btleplug` adapter listing, bounded scans, GATT service/characteristic discovery, decoded sensor reads, bounded subscriptions, and gated characteristic writes.
- `hwctl-printer`: Win32 Print Spooler backend (with CUPS/`lp` fallback on non-Windows), `tcp://host:9100` and atomic `file://` transports, and ZPL II, TSPL, ESC/POS, and plain-text label composition.
- `skills/hwctl/SKILL.md` agent skill for hardware discovery, dry-run inspection, and safe execution.
