# hwctl

[English](https://github.com/acus9345/hwctl/blob/main/README.md)

面向序列埠、USB 裝置、低功耗藍牙（BLE）與印表機的 Rust 命令列工具及 stdio MCP 伺服器。

## 功能範圍

- **序列埠（Serial）：** 列出連接埠並附加開發板／VID:PID 識別提示，讀取有限長度的感測器資料流（`auto`、`json`、`kv`、`csv`、`lines`、`hex`），支援寫入、查詢、重設（`dtr-rts`、`1200-touch`），以及透過外部燒錄工具或 UF2 複製進行韌體燒錄。
- **USB：** 透過純 Rust 的 `nusb` 列舉裝置（無需 `libusb` DLL），檢視描述元與匯流排樹狀結構，並執行受安全原則限制的端點與控制傳輸。
- **低功耗藍牙（BLE）：** 列出介面卡、執行限時掃描、檢視 GATT 服務、讀取已解碼感測器數值（電量、溫度、濕度、氣壓、心率、Nordic UART）、支援次數與時間上限的訂閱，以及受確認機制保護的寫入。
- **印表機（Printers）：** 查詢作業系統列印佇列（Windows 使用 Win32 Print Spooler，其餘平台使用 CUPS／`lp`），支援 TCP:9100 或原子寫入 `file://` 輸出，並可編排 ZPL II、TSPL、ESC/POS 與純文字標籤。
- **MCP：** 透過標準輸入輸出 JSON-RPC 2.0（`hwctl mcp`）提供所有子系統工具。

## 預設安全機制

- **唯讀命令直接執行：** `list`、`doctor`、`info`、`tree`、`scan`、`read`、`subscribe`、`adapters`、`status`、`jobs`、`alias list`。
- **變更命令預設僅預覽：** `serial write|query|reset|flash`、`usb write|control`、`ble write` 與 `printer print|label|cancel` 預設只回傳 dry-run 預覽，需加上 `--apply`（或 `--confirm`）才會實際執行。
- **USB 裝置類別防護：** 原始 USB 寫入預設封鎖 HID、Hub、音訊與網路／無線類別，除非明確指定 `--allow-system-device`。通道介面卡（`sing-box`、`wintun`、`tap-windows`）一律封鎖。
- **有限 I/O 超時：** 所有阻塞式讀取、掃描、訂閱與燒錄命令皆強制套用超時上限（`--timeout-ms`）。

## 安裝與建置

```bash
cargo install hwctl
```

或從原始碼建置：

```bash
cargo build --release -p hwctl
```

執行檔會輸出至 `target/release/hwctl`（Windows 為 `target/release/hwctl.exe`）。

## 使用範例

```bash
# 探索已連接硬體並檢查工具狀態
hwctl list --json
hwctl doctor --json

# 儲存與使用裝置別名（~/.hwctl/config.toml 或 --config <path>）
hwctl alias set devkit serial:COM3
hwctl alias list

# 讀取序列埠感測器與燒錄開發板（先預覽，確認後再加 --apply）
hwctl serial read COM3 --baud 115200 --lines 5 --parse auto --json
hwctl flash E:\ --firmware build.uf2 --tool uf2 --json
hwctl flash E:\ --firmware build.uf2 --tool uf2 --apply --json

# 檢視 USB 裝置
hwctl usb list
hwctl usb tree --json
hwctl usb info usb:303a:1001 --json

# 低功耗藍牙掃描與 GATT 感測器讀取
hwctl ble adapters --json
hwctl ble scan --timeout-ms 4000 --json
hwctl ble read ble:aa:bb:cc:dd:ee:ff --char temperature --json

# 列印標籤（先 dry-run 預覽，確認後再加 --apply）
hwctl label file://label.zpl --lang zpl --title "Board #4" --qr "https://qlinter.org" --json
hwctl label file://label.zpl --lang zpl --title "Board #4" --qr "https://qlinter.org" --apply --json

# 啟動 stdio MCP 伺服器
hwctl mcp
```

## JSON 輸出信封格式

加上 `--json` 或設定環境變數 `HWCTL_JSON=1` 後，標準輸出只會印出單一 JSON 物件：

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

發生錯誤時會回傳 `"ok": false`，並包含 `error.code`、`error.message`、選填的 `error.hint` / `error.candidates`，以及非零結束碼。

## Workspace 套件結構

| Crate | 用途 |
| :--- | :--- |
| `crates/hwctl-core` | 輸出信封、錯誤碼、裝置選擇器、安全原則、感測器解析器、VID/PID 與 GATT 註冊表、設定檔與後端 trait |
| `crates/hwctl-serial` | 序列埠傳輸、有限讀取器、外部燒錄工具封裝與 UF2 磁碟複製 |
| `crates/hwctl-usb` | 純 Rust `nusb` 裝置列舉、描述元、匯流排樹狀結構與受限傳輸 |
| `crates/hwctl-ble` | `btleplug` 介面卡管理、掃描、GATT 讀取／訂閱／寫入 |
| `crates/hwctl-printer` | Win32 Print Spooler／CUPS 後備實作、TCP:9100、`file://` 與標籤編排器 |
| `crates/hwctl` | 整合 CLI 執行檔與 `hwctl mcp` stdio 伺服器 |

## 限制

- 實際硬體操作需要對應的作業系統權限（COM 埠存取權、原始 USB 傳輸所需的 WinUSB/udev 權限、已啟用的藍牙介面卡、已安裝的列印佇列服務）。
- 若未使用內建 UF2 複製，外部開發板燒錄需依賴主機上已安裝的對應 CLI 工具（`esptool`、`avrdude`、`probe-rs`、`arduino-cli`、`dfu-util`、`stm32flash`、`bossac` 或 `picotool`）。

## 授權

MIT — 詳見 [LICENSE](https://github.com/acus9345/hwctl/blob/main/LICENSE)。
