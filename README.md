# hwctl

[繁體中文](https://github.com/acus9345/hwctl/blob/main/README_zh.md)

A Rust CLI and stdio MCP server for serial ports, USB devices, Bluetooth LE peripherals, and printers.

## What it does

- **Serial:** list ports with board/VID:PID hints, read bounded sensor streams (`auto`, `json`, `kv`, `csv`, `lines`, `hex`), write, query, reset (`dtr-rts`, `1200-touch`), and flash via external tools or UF2 copy.
- **USB:** enumerate devices via pure-Rust `nusb` (no `libusb` DLLs), inspect descriptors, render bus trees, and run safety-gated endpoint/control transfers.
- **Bluetooth LE:** list adapters, run bounded scans, inspect GATT services, read decoded sensors (battery, temperature, humidity, pressure, heart rate, Nordic UART), subscribe with count/timeout caps, and run gated writes.
- **Printers:** query OS print queues (Win32 Print Spooler on Windows, CUPS/`lp` elsewhere), send raw TCP:9100 or atomic `file://` jobs, and compose ZPL II, TSPL, ESC/POS, or plain-text labels.
- **MCP:** expose every subsystem over stdin/stdout JSON-RPC 2.0 (`hwctl mcp`).

## Safety defaults

- **Read-only commands run directly:** `list`, `doctor`, `info`, `tree`, `scan`, `read`, `subscribe`, `adapters`, `status`, `jobs`, `alias list`.
- **Mutating commands preview first:** `serial write|query|reset|flash`, `usb write|control`, `ble write`, and `printer print|label|cancel` return a dry-run preview by default. Pass `--apply` (or `--confirm`) to execute.
- **USB class guardrails:** raw USB writes block HID, Hub, Audio, and Network/Wireless classes unless `--allow-system-device` is set. Tunnel adapters (`sing-box`, `wintun`, `tap-windows`) are always blocked.
- **Bounded I/O:** every blocking read, scan, subscription, and flash command enforces a timeout (`--timeout-ms`).

## Install and build

```bash
cargo install hwctl
```

Or build from source:

```bash
cargo build --release -p hwctl
```

The binary is written to `target/release/hwctl` (`target/release/hwctl.exe` on Windows).

## Usage

```bash
# Discover connected hardware and check tool health
hwctl list --json
hwctl doctor --json

# Save and use device aliases (~/.hwctl/config.toml or --config <path>)
hwctl alias set devkit serial:COM3
hwctl alias list

# Serial sensor read and board flash (preview first, then --apply)
hwctl serial read COM3 --baud 115200 --lines 5 --parse auto --json
hwctl flash E:\ --firmware build.uf2 --tool uf2 --json
hwctl flash E:\ --firmware build.uf2 --tool uf2 --apply --json

# USB inspection
hwctl usb list
hwctl usb tree --json
hwctl usb info usb:303a:1001 --json

# Bluetooth LE discovery and GATT sensor reads
hwctl ble adapters --json
hwctl ble scan --timeout-ms 4000 --json
hwctl ble read ble:aa:bb:cc:dd:ee:ff --char temperature --json

# Label printing (dry-run preview, then --apply)
hwctl label file://label.zpl --lang zpl --title "Board #4" --qr "https://qlinter.org" --json
hwctl label file://label.zpl --lang zpl --title "Board #4" --qr "https://qlinter.org" --apply --json

# Run stdio MCP server
hwctl mcp
```

## JSON output envelope

Pass `--json` or set `HWCTL_JSON=1` to emit a single JSON object on stdout:

```json
{
  "v": 1,
  "ok": true,
  "command": "printer.label",
  "dry_run": true,
  "data": {},
  "warnings": []
}
```

Errors return `"ok": false` with `error.code`, `error.message`, optional `error.hint` / `error.candidates`, and a non-zero exit code.

## Workspace crates

| Crate | Role |
| :--- | :--- |
| `crates/hwctl-core` | Output envelope, error codes, device selector, safety policy, sensor parser, VID/PID & GATT registries, config, backend traits |
| `crates/hwctl-serial` | Serial transport, bounded reader, external flashers, UF2 drive copy |
| `crates/hwctl-usb` | Pure-Rust `nusb` enumeration, descriptors, tree, gated transfers |
| `crates/hwctl-ble` | `btleplug` adapters, scan, GATT reads/subscriptions/writes |
| `crates/hwctl-printer` | Win32 Print Spooler / CUPS fallback, TCP:9100, `file://`, label composer |
| `crates/hwctl` | Unified CLI binary and `hwctl mcp` stdio server |

## Limits

- Live hardware actions require host OS permissions (COM port access, WinUSB/udev permissions for raw USB transfers, enabled Bluetooth adapter, installed print spooler).
- External board flashing depends on the corresponding host CLI (`esptool`, `avrdude`, `probe-rs`, `arduino-cli`, `dfu-util`, `stm32flash`, `bossac`, or `picotool`) unless using built-in UF2 copy.

## License

MIT — see [LICENSE](https://github.com/acus9345/hwctl/blob/main/LICENSE).
