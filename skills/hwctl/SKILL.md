---
name: hwctl
description: Discover and operate serial ports, USB devices, Bluetooth LE peripherals, and printers via the `hwctl` CLI or `hwctl mcp` stdio server. Use when an agent needs to read a sensor, inspect USB/BLE hardware, flash a microcontroller, or print a label safely with dry-run previews and structured JSON output.
---

# hwctl

Use `hwctl` to inspect and control local hardware without writing ad-hoc scripts.

## Workflow

1. **Discover hardware first:** run `hwctl list --json` and `hwctl doctor --json`.
2. **Use canonical IDs or aliases:** prefer `serial:COM3`, `usb:303a:1001`, `ble:aa:bb:cc:dd:ee:ff`, `printer:<name>`, or a saved alias (`hwctl alias set <name> <target>`).
3. **Preview before mutating:** run any write, reset, flash, or print command without `--apply` first. Inspect `dry_run: true`, `data.preview`, and `safety_checks`.
4. **Apply explicitly:** re-run with `--apply` (or `apply: true` in MCP) only after verifying the preview target and payload.

## Commands

### Discovery & aliases

- `hwctl list [--kind serial|usb|ble|printer] --json`
- `hwctl doctor --json`
- `hwctl alias list|set <name> <target>|remove <name> [--config <path>] --json`

### Serial & board flashing

- `hwctl serial list --json`
- `hwctl serial info <target> --json`
- `hwctl serial read <target> [--baud 115200] [--lines N] [--bytes N] [--until REGEX] [--parse auto|json|kv|csv|lines|hex] [--timeout-ms 5000] --json`
- `hwctl serial write <target> (--utf8 STR | --hex HEX | --file PATH) [--newline none|lf|crlf] [--apply] --json`
- `hwctl serial query <target> --send STR [--until REGEX] [--parse auto|...] [--apply] --json`
- `hwctl serial reset <target> [--mode dtr-rts|1200-touch] [--apply] --json`
- `hwctl flash <target> --firmware PATH [--board auto|esp32|arduino|rp2040|stm32|uf2] [--tool auto|esptool|avrdude|probe-rs|arduino-cli|dfu-util|stm32flash|bossac|picotool|uf2] [--apply] --json`

### USB

- `hwctl usb list --json`
- `hwctl usb tree --json`
- `hwctl usb info <target> --json`
- `hwctl usb read <target> --interface N --endpoint HEX --len N [--timeout-ms 5000] --json`
- `hwctl usb write <target> --interface N --endpoint HEX (--hex HEX | --utf8 STR | --file PATH) [--allow-system-device] [--apply] --json`
- `hwctl usb control <target> --request-type HEX --request HEX --value HEX --index HEX [--len N | --hex HEX] [--allow-system-device] [--apply] --json`

### Bluetooth LE

- `hwctl ble adapters --json`
- `hwctl ble scan [--timeout-ms 5000] [--name SUBSTR] [--service UUID] --json`
- `hwctl ble info <target> [--timeout-ms 8000] --json`
- `hwctl ble read <target> --char <uuid-or-name> [--timeout-ms 8000] --json`
- `hwctl ble subscribe <target> --char <uuid-or-name> [--count 10] [--timeout-ms 10000] --json`
- `hwctl ble write <target> --char <uuid-or-name> (--utf8 STR | --hex HEX | --base64 B64) [--without-response] [--apply] --json`

Known characteristic names accepted by `--char`: `battery`, `temperature`, `humidity`, `pressure`, `heart_rate`, `device_name`, `manufacturer`, `nus_tx`, `nus_rx`.

### Printers & labels

- `hwctl printer list --json`
- `hwctl printer status <target> --json`
- `hwctl printer jobs <target> --json`
- `hwctl printer print <target> (--text STR | --file PATH | --hex HEX) [--lang raw|text|zpl|tspl|escpos] [--copies 1] [--apply] --json`
- `hwctl label <target> --lang zpl|tspl|escpos|text [--title STR] [--text STR]... [--barcode STR] [--qr STR] [--width-mm 50] [--height-mm 30] [--copies 1] [--cut] [--apply] --json`
- `hwctl printer cancel <target> --job-id N [--apply] --json`

Use `file://path/to/out.zpl` to verify generated label output before sending to a physical printer or `tcp://host:9100`.

### MCP server

Start `hwctl mcp` over stdio to expose `hw_list`, `hw_doctor`, `serial_*`, `usb_*`, `ble_*`, and `printer_*` tools. Mutating MCP tools default to dry-run preview unless `apply: true` is passed.

## Safety rules

- Never pass `--allow-system-device` for HID keyboards/mice, USB hubs, audio, or network adapters unless the user explicitly approves.
- Never target tunnel or proxy adapters (`sing-box`, `wintun`, `tap-windows`); `hwctl` rejects them unconditionally.
- Always keep bounded timeouts (`--timeout-ms`) on reads, scans, and subscriptions.
