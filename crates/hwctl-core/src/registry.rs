//! Known USB VID/PID hardware database and standard BLE GATT service,
//! characteristic UUID, and binary sensor decoder registry.

use serde::{Deserialize, Serialize};
use serde_json::{json, Number, Value};

use crate::envelope::{HwError, HwResult};

/// Broad hardware category for a known USB VID:PID entry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsbDeviceCategory {
    Board,
    SerialBridge,
    DebugProbe,
    Printer,
    Other,
}

/// Static descriptor for a known USB device in the built-in registry.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct KnownUsbDevice {
    pub vid: u16,
    pub pid: u16,
    pub vendor: &'static str,
    pub product: &'static str,
    pub category: UsbDeviceCategory,
    pub board_family: Option<&'static str>,
    pub default_flash_tool: Option<&'static str>,
}

const KNOWN_USB_VENDORS: &[(u16, &str)] = &[
    (0x303A, "Espressif Systems"),
    (0x2341, "Arduino SA"),
    (0x2A03, "Arduino.org"),
    (0x2E8A, "Raspberry Pi"),
    (0x0483, "STMicroelectronics"),
    (0x0403, "FTDI"),
    (0x10C4, "Silicon Labs"),
    (0x1A86, "WCH (QinHeng Electronics)"),
    (0x1915, "Nordic Semiconductor"),
    (0x1366, "SEGGER"),
    (0x0A5F, "Zebra Technologies"),
    (0x04F9, "Brother Industries"),
    (0x0922, "Dymo (Sanford)"),
    (0x04B8, "Seiko Epson"),
];

const KNOWN_USB_DEVICES: &[KnownUsbDevice] = &[
    // Espressif
    KnownUsbDevice {
        vid: 0x303A,
        pid: 0x1001,
        vendor: "Espressif Systems",
        product: "ESP32 USB JTAG/Serial Debug Unit",
        category: UsbDeviceCategory::Board,
        board_family: Some("esp32"),
        default_flash_tool: Some("esptool"),
    },
    KnownUsbDevice {
        vid: 0x303A,
        pid: 0x0002,
        vendor: "Espressif Systems",
        product: "ESP32-S2 USB CDC/DFU",
        category: UsbDeviceCategory::Board,
        board_family: Some("esp32"),
        default_flash_tool: Some("esptool"),
    },
    KnownUsbDevice {
        vid: 0x303A,
        pid: 0x0009,
        vendor: "Espressif Systems",
        product: "ESP32-S3 USB CDC/DFU",
        category: UsbDeviceCategory::Board,
        board_family: Some("esp32"),
        default_flash_tool: Some("esptool"),
    },
    // Arduino
    KnownUsbDevice {
        vid: 0x2341,
        pid: 0x0043,
        vendor: "Arduino SA",
        product: "Arduino Uno R3",
        category: UsbDeviceCategory::Board,
        board_family: Some("arduino"),
        default_flash_tool: Some("avrdude"),
    },
    KnownUsbDevice {
        vid: 0x2341,
        pid: 0x0042,
        vendor: "Arduino SA",
        product: "Arduino Mega 2560 R3",
        category: UsbDeviceCategory::Board,
        board_family: Some("arduino"),
        default_flash_tool: Some("avrdude"),
    },
    KnownUsbDevice {
        vid: 0x2341,
        pid: 0x8036,
        vendor: "Arduino SA",
        product: "Arduino Leonardo",
        category: UsbDeviceCategory::Board,
        board_family: Some("arduino"),
        default_flash_tool: Some("avrdude"),
    },
    KnownUsbDevice {
        vid: 0x2341,
        pid: 0x0058,
        vendor: "Arduino SA",
        product: "Arduino Nano Every",
        category: UsbDeviceCategory::Board,
        board_family: Some("arduino"),
        default_flash_tool: Some("arduino-cli"),
    },
    KnownUsbDevice {
        vid: 0x2341,
        pid: 0x0069,
        vendor: "Arduino SA",
        product: "Arduino Uno R4 Minima",
        category: UsbDeviceCategory::Board,
        board_family: Some("arduino"),
        default_flash_tool: Some("dfu-util"),
    },
    KnownUsbDevice {
        vid: 0x2341,
        pid: 0x1002,
        vendor: "Arduino SA",
        product: "Arduino Uno R4 WiFi",
        category: UsbDeviceCategory::Board,
        board_family: Some("arduino"),
        default_flash_tool: Some("arduino-cli"),
    },
    KnownUsbDevice {
        vid: 0x2A03,
        pid: 0x0043,
        vendor: "Arduino.org",
        product: "Arduino Uno",
        category: UsbDeviceCategory::Board,
        board_family: Some("arduino"),
        default_flash_tool: Some("avrdude"),
    },
    // Raspberry Pi
    KnownUsbDevice {
        vid: 0x2E8A,
        pid: 0x0003,
        vendor: "Raspberry Pi",
        product: "RP2040 Bootloader (BOOTSEL)",
        category: UsbDeviceCategory::Board,
        board_family: Some("rp2040"),
        default_flash_tool: Some("uf2"),
    },
    KnownUsbDevice {
        vid: 0x2E8A,
        pid: 0x000A,
        vendor: "Raspberry Pi",
        product: "Raspberry Pi Pico CDC Serial",
        category: UsbDeviceCategory::Board,
        board_family: Some("rp2040"),
        default_flash_tool: Some("picotool"),
    },
    KnownUsbDevice {
        vid: 0x2E8A,
        pid: 0x000C,
        vendor: "Raspberry Pi",
        product: "Raspberry Pi Debug Probe (CMSIS-DAP)",
        category: UsbDeviceCategory::DebugProbe,
        board_family: Some("rp2040"),
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x2E8A,
        pid: 0x000F,
        vendor: "Raspberry Pi",
        product: "RP2350 Bootloader (BOOTSEL)",
        category: UsbDeviceCategory::Board,
        board_family: Some("rp2040"),
        default_flash_tool: Some("uf2"),
    },
    // STMicroelectronics
    KnownUsbDevice {
        vid: 0x0483,
        pid: 0x3748,
        vendor: "STMicroelectronics",
        product: "ST-LINK/V2",
        category: UsbDeviceCategory::DebugProbe,
        board_family: Some("stm32"),
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x0483,
        pid: 0x374B,
        vendor: "STMicroelectronics",
        product: "ST-LINK/V2-1",
        category: UsbDeviceCategory::DebugProbe,
        board_family: Some("stm32"),
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x0483,
        pid: 0x374E,
        vendor: "STMicroelectronics",
        product: "ST-LINK/V3",
        category: UsbDeviceCategory::DebugProbe,
        board_family: Some("stm32"),
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x0483,
        pid: 0x374F,
        vendor: "STMicroelectronics",
        product: "ST-LINK/V3 (VCP)",
        category: UsbDeviceCategory::DebugProbe,
        board_family: Some("stm32"),
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x0483,
        pid: 0x5740,
        vendor: "STMicroelectronics",
        product: "STM32 Virtual COM Port",
        category: UsbDeviceCategory::Board,
        board_family: Some("stm32"),
        default_flash_tool: Some("stm32flash"),
    },
    KnownUsbDevice {
        vid: 0x0483,
        pid: 0xDF11,
        vendor: "STMicroelectronics",
        product: "STM32 DFU Bootloader",
        category: UsbDeviceCategory::Board,
        board_family: Some("stm32"),
        default_flash_tool: Some("dfu-util"),
    },
    // FTDI
    KnownUsbDevice {
        vid: 0x0403,
        pid: 0x6001,
        vendor: "FTDI",
        product: "FT232R USB-UART",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0403,
        pid: 0x6010,
        vendor: "FTDI",
        product: "FT2232 Dual USB-UART/JTAG",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0403,
        pid: 0x6011,
        vendor: "FTDI",
        product: "FT4232 Quad USB-UART",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0403,
        pid: 0x6014,
        vendor: "FTDI",
        product: "FT232H USB-UART/SPI/JTAG",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0403,
        pid: 0x6015,
        vendor: "FTDI",
        product: "FT231X USB-UART",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    // Silicon Labs
    KnownUsbDevice {
        vid: 0x10C4,
        pid: 0xEA60,
        vendor: "Silicon Labs",
        product: "CP2102/CP2109 USB-UART Bridge",
        category: UsbDeviceCategory::SerialBridge,
        board_family: Some("esp32"),
        default_flash_tool: Some("esptool"),
    },
    KnownUsbDevice {
        vid: 0x10C4,
        pid: 0xEA70,
        vendor: "Silicon Labs",
        product: "CP2105 Dual USB-UART Bridge",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x10C4,
        pid: 0xEA71,
        vendor: "Silicon Labs",
        product: "CP2108 Quad USB-UART Bridge",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    // WCH CH340 / CH9102
    KnownUsbDevice {
        vid: 0x1A86,
        pid: 0x7523,
        vendor: "WCH (QinHeng Electronics)",
        product: "CH340 USB-Serial",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x1A86,
        pid: 0x5523,
        vendor: "WCH (QinHeng Electronics)",
        product: "CH341 USB-Serial",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x1A86,
        pid: 0x55D3,
        vendor: "WCH (QinHeng Electronics)",
        product: "CH343 USB-Serial",
        category: UsbDeviceCategory::SerialBridge,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x1A86,
        pid: 0x55D4,
        vendor: "WCH (QinHeng Electronics)",
        product: "CH9102 USB-Serial",
        category: UsbDeviceCategory::SerialBridge,
        board_family: Some("esp32"),
        default_flash_tool: Some("esptool"),
    },
    // Nordic Semiconductor
    KnownUsbDevice {
        vid: 0x1915,
        pid: 0x521F,
        vendor: "Nordic Semiconductor",
        product: "nRF52840 Dongle Bootloader",
        category: UsbDeviceCategory::Board,
        board_family: Some("nrf52"),
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x1915,
        pid: 0x520F,
        vendor: "Nordic Semiconductor",
        product: "nRF52 USB CDC",
        category: UsbDeviceCategory::Board,
        board_family: Some("nrf52"),
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x1915,
        pid: 0x5300,
        vendor: "Nordic Semiconductor",
        product: "nRF5340 Development Kit",
        category: UsbDeviceCategory::Board,
        board_family: Some("nrf53"),
        default_flash_tool: Some("probe-rs"),
    },
    // SEGGER
    KnownUsbDevice {
        vid: 0x1366,
        pid: 0x0101,
        vendor: "SEGGER",
        product: "J-Link Debug Probe",
        category: UsbDeviceCategory::DebugProbe,
        board_family: None,
        default_flash_tool: Some("probe-rs"),
    },
    KnownUsbDevice {
        vid: 0x1366,
        pid: 0x1015,
        vendor: "SEGGER",
        product: "J-Link OB (CDC + SWD)",
        category: UsbDeviceCategory::DebugProbe,
        board_family: None,
        default_flash_tool: Some("probe-rs"),
    },
    // Zebra Label Printers
    KnownUsbDevice {
        vid: 0x0A5F,
        pid: 0x0081,
        vendor: "Zebra Technologies",
        product: "GK420d Label Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0A5F,
        pid: 0x0120,
        vendor: "Zebra Technologies",
        product: "ZD420 Label Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0A5F,
        pid: 0x0164,
        vendor: "Zebra Technologies",
        product: "ZD421 Label Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    // Brother Label Printers
    KnownUsbDevice {
        vid: 0x04F9,
        pid: 0x2042,
        vendor: "Brother Industries",
        product: "QL-700 Label Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x04F9,
        pid: 0x209B,
        vendor: "Brother Industries",
        product: "QL-800 Label Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x04F9,
        pid: 0x209C,
        vendor: "Brother Industries",
        product: "QL-810W Label Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x04F9,
        pid: 0x209D,
        vendor: "Brother Industries",
        product: "QL-820NWB Label Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    // Dymo Label Printers
    KnownUsbDevice {
        vid: 0x0922,
        pid: 0x0020,
        vendor: "Dymo (Sanford)",
        product: "LabelWriter 450",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0922,
        pid: 0x0021,
        vendor: "Dymo (Sanford)",
        product: "LabelWriter 450 Turbo",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0922,
        pid: 0x0022,
        vendor: "Dymo (Sanford)",
        product: "LabelWriter 4XL",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x0922,
        pid: 0x0028,
        vendor: "Dymo (Sanford)",
        product: "LabelWriter 550",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    // Epson POS / Receipt / Label Printers
    KnownUsbDevice {
        vid: 0x04B8,
        pid: 0x0202,
        vendor: "Seiko Epson",
        product: "TM-T88 Series Thermal Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x04B8,
        pid: 0x0E15,
        vendor: "Seiko Epson",
        product: "TM-T20II Thermal Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
    KnownUsbDevice {
        vid: 0x04B8,
        pid: 0x0E28,
        vendor: "Seiko Epson",
        product: "TM-T20III Thermal Printer",
        category: UsbDeviceCategory::Printer,
        board_family: None,
        default_flash_tool: None,
    },
];

/// Return the full static USB VID:PID registry table.
pub fn known_usb_devices() -> &'static [KnownUsbDevice] {
    KNOWN_USB_DEVICES
}

/// Look up an exact USB `(vid, pid)` pair in the built-in registry.
pub fn lookup_usb_device(vid: u16, pid: u16) -> Option<&'static KnownUsbDevice> {
    KNOWN_USB_DEVICES
        .iter()
        .find(|d| d.vid == vid && d.pid == pid)
}

/// Look up a USB vendor name by `vid`.
pub fn lookup_usb_vendor(vid: u16) -> Option<&'static str> {
    KNOWN_USB_VENDORS
        .iter()
        .find(|(v, _)| *v == vid)
        .map(|(_, name)| *name)
}

// ============================================================================
// Standard BLE GATT Services, Characteristics, and Decoders
// ============================================================================

/// Whether a GATT registry entry describes a service or a characteristic.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GattKind {
    Service,
    Characteristic,
}

/// Known BLE GATT service or characteristic entry.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct GattEntry {
    pub uuid: &'static str,
    pub short_id: Option<u16>,
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub kind: GattKind,
}

pub const NORDIC_UART_SERVICE_UUID: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
pub const NORDIC_UART_RX_UUID: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
pub const NORDIC_UART_TX_UUID: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";

const GATT_SERVICES: &[GattEntry] = &[
    GattEntry {
        uuid: "00001800-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x1800),
        name: "Generic Access",
        aliases: &["generic_access", "gap"],
        kind: GattKind::Service,
    },
    GattEntry {
        uuid: "00001801-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x1801),
        name: "Generic Attribute",
        aliases: &["generic_attribute", "gatt"],
        kind: GattKind::Service,
    },
    GattEntry {
        uuid: "00001809-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x1809),
        name: "Health Thermometer",
        aliases: &["health_thermometer", "thermometer"],
        kind: GattKind::Service,
    },
    GattEntry {
        uuid: "0000180a-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x180A),
        name: "Device Information",
        aliases: &["device_information", "device_info", "dis"],
        kind: GattKind::Service,
    },
    GattEntry {
        uuid: "0000180d-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x180D),
        name: "Heart Rate",
        aliases: &["heart_rate_service", "hrs"],
        kind: GattKind::Service,
    },
    GattEntry {
        uuid: "0000180f-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x180F),
        name: "Battery Service",
        aliases: &["battery_service", "bas"],
        kind: GattKind::Service,
    },
    GattEntry {
        uuid: "0000181a-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x181A),
        name: "Environmental Sensing",
        aliases: &["environmental_sensing", "ess"],
        kind: GattKind::Service,
    },
    GattEntry {
        uuid: NORDIC_UART_SERVICE_UUID,
        short_id: None,
        name: "Nordic UART Service",
        aliases: &["nordic_uart", "nus"],
        kind: GattKind::Service,
    },
];

const GATT_CHARACTERISTICS: &[GattEntry] = &[
    GattEntry {
        uuid: "00002a00-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A00),
        name: "Device Name",
        aliases: &["device_name", "name"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a19-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A19),
        name: "Battery Level",
        aliases: &["battery_level", "battery"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a24-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A24),
        name: "Model Number String",
        aliases: &["model_number", "model"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a25-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A25),
        name: "Serial Number String",
        aliases: &["serial_number", "serial"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a26-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A26),
        name: "Firmware Revision String",
        aliases: &["firmware_revision", "firmware"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a27-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A27),
        name: "Hardware Revision String",
        aliases: &["hardware_revision", "hardware"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a28-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A28),
        name: "Software Revision String",
        aliases: &["software_revision", "software"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a29-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A29),
        name: "Manufacturer Name String",
        aliases: &["manufacturer_name", "manufacturer"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a37-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A37),
        name: "Heart Rate Measurement",
        aliases: &["heart_rate", "heart_rate_measurement", "hr"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a6d-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A6D),
        name: "Pressure",
        aliases: &["pressure"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a6e-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A6E),
        name: "Temperature",
        aliases: &["temperature", "temp"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: "00002a6f-0000-1000-8000-00805f9b34fb",
        short_id: Some(0x2A6F),
        name: "Humidity",
        aliases: &["humidity", "hum"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: NORDIC_UART_RX_UUID,
        short_id: None,
        name: "Nordic UART RX",
        aliases: &["nus_rx", "uart_rx", "nordic_uart_rx"],
        kind: GattKind::Characteristic,
    },
    GattEntry {
        uuid: NORDIC_UART_TX_UUID,
        short_id: None,
        name: "Nordic UART TX",
        aliases: &["nus_tx", "uart_tx", "nordic_uart_tx"],
        kind: GattKind::Characteristic,
    },
];

/// Expand a 16-bit Bluetooth SIG assigned number into its canonical 128-bit UUID.
pub fn bluetooth_base_uuid(short_id: u16) -> String {
    format!("0000{short_id:04x}-0000-1000-8000-00805f9b34fb")
}

/// Normalize a 16-bit (`2a19`, `0x2A19`) or 128-bit UUID string to canonical lowercase 128-bit form.
pub fn normalize_gatt_uuid(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let hex_body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);

    if hex_body.len() == 4 && hex_body.bytes().all(|b| b.is_ascii_hexdigit()) {
        let short = u16::from_str_radix(hex_body, 16).ok()?;
        return Some(bluetooth_base_uuid(short));
    }

    if is_full_uuid(trimmed) {
        return Some(trimmed.to_ascii_lowercase());
    }

    None
}

fn is_full_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Resolve a GATT UUID or friendly alias name (e.g. `"battery"`, `"0x2A6E"`,
/// `"temperature"`, `"nus_tx"`, or a full 128-bit UUID) into canonical 128-bit lowercase form.
pub fn resolve_gatt_uuid(input: &str) -> HwResult<String> {
    if let Some(norm) = normalize_gatt_uuid(input) {
        return Ok(norm);
    }

    let key = input
        .trim()
        .to_ascii_lowercase()
        .replace(['-', ' '], "_");

    for entry in GATT_CHARACTERISTICS.iter().chain(GATT_SERVICES.iter()) {
        if entry.name.to_ascii_lowercase().replace(' ', "_") == key
            || entry.aliases.contains(&key.as_str())
        {
            return Ok(entry.uuid.to_string());
        }
    }

    Err(HwError::invalid_input_with_hint(
        format!("unrecognized BLE GATT UUID or name '{input}'"),
        "Pass a 16-bit UUID (e.g. 2a19), 128-bit UUID, or known name (battery, temperature, humidity, heart_rate, nus_tx).",
    ))
}

/// Look up a known GATT service by 16-bit or 128-bit UUID.
pub fn lookup_gatt_service(uuid: &str) -> Option<&'static GattEntry> {
    let norm = normalize_gatt_uuid(uuid)?;
    GATT_SERVICES.iter().find(|e| e.uuid == norm)
}

/// Look up a known GATT characteristic by 16-bit or 128-bit UUID.
pub fn lookup_gatt_characteristic(uuid: &str) -> Option<&'static GattEntry> {
    let norm = normalize_gatt_uuid(uuid)?;
    GATT_CHARACTERISTICS.iter().find(|e| e.uuid == norm)
}

/// Decoded representation of a BLE GATT characteristic payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecodedGattValue {
    pub uuid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub raw_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoded: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

/// Decode raw bytes read/notified from a BLE GATT characteristic.
pub fn decode_gatt_value(uuid: &str, bytes: &[u8]) -> DecodedGattValue {
    let norm = normalize_gatt_uuid(uuid).unwrap_or_else(|| uuid.trim().to_ascii_lowercase());
    let entry = lookup_gatt_characteristic(&norm);
    let name = entry.map(|e| e.name.to_string());
    let raw_hex = hex::encode(bytes);

    match entry.and_then(|e| e.short_id) {
        // Battery Level (0x2A19): u8 percentage 0..=100
        Some(0x2A19) if !bytes.is_empty() => {
            let pct = bytes[0];
            DecodedGattValue {
                uuid: norm,
                name,
                raw_hex,
                decoded: Some(Value::from(pct)),
                unit: Some("%".to_string()),
                display: Some(format!("{pct}%")),
            }
        }
        // Temperature (0x2A6E): sint16 LE, resolution 0.01 °C
        Some(0x2A6E) if bytes.len() >= 2 => {
            let raw_i16 = i16::from_le_bytes([bytes[0], bytes[1]]);
            let celsius = round_2dp(f64::from(raw_i16) * 0.01);
            DecodedGattValue {
                uuid: norm,
                name,
                raw_hex,
                decoded: Number::from_f64(celsius).map(Value::Number),
                unit: Some("°C".to_string()),
                display: Some(format!("{celsius:.2} °C")),
            }
        }
        // Humidity (0x2A6F): uint16 LE, resolution 0.01 %RH
        Some(0x2A6F) if bytes.len() >= 2 => {
            let raw_u16 = u16::from_le_bytes([bytes[0], bytes[1]]);
            let rh = round_2dp(f64::from(raw_u16) * 0.01);
            DecodedGattValue {
                uuid: norm,
                name,
                raw_hex,
                decoded: Number::from_f64(rh).map(Value::Number),
                unit: Some("%RH".to_string()),
                display: Some(format!("{rh:.2} %RH")),
            }
        }
        // Pressure (0x2A6D): uint32 LE, resolution 0.1 Pa
        Some(0x2A6D) if bytes.len() >= 4 => {
            let raw_u32 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let pa = (f64::from(raw_u32) * 0.1 * 10.0).round() / 10.0;
            DecodedGattValue {
                uuid: norm,
                name,
                raw_hex,
                decoded: Number::from_f64(pa).map(Value::Number),
                unit: Some("Pa".to_string()),
                display: Some(format!("{pa:.1} Pa")),
            }
        }
        // Heart Rate Measurement (0x2A37)
        Some(0x2A37) => decode_heart_rate(norm, name, raw_hex, bytes),
        // Standard UTF-8 string characteristics
        Some(0x2A00 | 0x2A24 | 0x2A25 | 0x2A26 | 0x2A27 | 0x2A28 | 0x2A29) => {
            decode_utf8_fallback(norm, name, raw_hex, bytes)
        }
        _ => {
            // Nordic UART TX/RX and unknown characteristics: try printable UTF-8 fallback.
            decode_utf8_fallback(norm, name, raw_hex, bytes)
        }
    }
}

fn decode_heart_rate(
    uuid: String,
    name: Option<String>,
    raw_hex: String,
    bytes: &[u8],
) -> DecodedGattValue {
    if bytes.len() < 2 {
        return DecodedGattValue {
            uuid,
            name,
            raw_hex,
            decoded: None,
            unit: Some("bpm".to_string()),
            display: None,
        };
    }

    let flags = bytes[0];
    let is_u16 = (flags & 0x01) != 0;
    let contact_supported = (flags & 0x04) != 0;
    let contact_detected = (flags & 0x02) != 0;
    let has_energy = (flags & 0x08) != 0;
    let has_rr = (flags & 0x10) != 0;

    let (bpm, mut offset) = if is_u16 {
        if bytes.len() < 3 {
            return DecodedGattValue {
                uuid,
                name,
                raw_hex,
                decoded: None,
                unit: Some("bpm".to_string()),
                display: None,
            };
        }
        (u16::from_le_bytes([bytes[1], bytes[2]]), 3)
    } else {
        (u16::from(bytes[1]), 2)
    };

    let energy_expended_kj = if has_energy && bytes.len() >= offset + 2 {
        let val = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
        offset += 2;
        Some(val)
    } else {
        None
    };

    let mut rr_intervals_ms = Vec::new();
    if has_rr {
        while bytes.len() >= offset + 2 {
            let raw_rr = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
            let ms = round_2dp(f64::from(raw_rr) * 1000.0 / 1024.0);
            rr_intervals_ms.push(ms);
            offset += 2;
        }
    }

    let mut obj = serde_json::Map::new();
    obj.insert("bpm".to_string(), json!(bpm));
    if contact_supported {
        obj.insert("sensor_contact".to_string(), json!(contact_detected));
    }
    if let Some(kj) = energy_expended_kj {
        obj.insert("energy_expended_kj".to_string(), json!(kj));
    }
    if !rr_intervals_ms.is_empty() {
        obj.insert("rr_intervals_ms".to_string(), json!(rr_intervals_ms));
    }

    DecodedGattValue {
        uuid,
        name,
        raw_hex,
        decoded: Some(Value::Object(obj)),
        unit: Some("bpm".to_string()),
        display: Some(format!("{bpm} bpm")),
    }
}

fn decode_utf8_fallback(
    uuid: String,
    name: Option<String>,
    raw_hex: String,
    bytes: &[u8],
) -> DecodedGattValue {
    let trimmed = bytes
        .iter()
        .rposition(|&b| b != 0)
        .map_or(&[][..], |idx| &bytes[..=idx]);

    if let Ok(s) = std::str::from_utf8(trimmed) {
        let printable = s
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'));
        if printable && !s.is_empty() {
            return DecodedGattValue {
                uuid,
                name,
                raw_hex,
                decoded: Some(Value::String(s.to_string())),
                unit: None,
                display: Some(s.to_string()),
            };
        }
    }

    DecodedGattValue {
        uuid,
        name,
        raw_hex: raw_hex.clone(),
        decoded: None,
        unit: None,
        display: Some(format!("0x{raw_hex}")),
    }
}

fn round_2dp(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
