//! Shared backend traits and request/response DTOs for Serial, USB, BLE, and Printer.
//!
//! Slices S2–S5 implement these traits independently with zero cross-crate friction,
//! and Slice S6 wires them into the unified `hwctl` CLI and MCP server.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::device::{DeviceKind, DeviceSummary};
use crate::envelope::{HwError, HwResult};
use crate::registry::DecodedGattValue;
use crate::safety::{ActionPreview, ApplyMode, UsbClassDescriptor};
use crate::sensor::{ParseMode, ParsedSensorPayload};

// ============================================================================
// Serial Backend & DTOs (Slice S2)
// ============================================================================

/// Physical transport kind for a discovered serial port.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SerialPortKind {
    Usb,
    Bluetooth,
    Pci,
    Unknown,
}

/// Metadata for a discovered serial port.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SerialPortInfo {
    pub id: String,
    pub port_name: String,
    pub port_kind: SerialPortKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_flash_tool: Option<String>,
}

impl SerialPortInfo {
    pub fn to_device_summary(&self) -> DeviceSummary {
        let mut metadata = BTreeMap::new();
        if let Some(ref tool) = self.default_flash_tool {
            metadata.insert("default_flash_tool".to_string(), tool.clone());
        }
        DeviceSummary {
            id: self.id.clone(),
            kind: DeviceKind::Serial,
            name: self
                .product
                .clone()
                .unwrap_or_else(|| self.port_name.clone()),
            vendor_id: self.vid,
            product_id: self.pid,
            serial_number: self.serial_number.clone(),
            manufacturer: self.manufacturer.clone(),
            address: Some(self.port_name.clone()),
            board_hint: self.board_hint.clone(),
            metadata,
        }
    }
}

/// Line ending appended to `serial write` / `serial query` payloads.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum NewlineMode {
    #[default]
    None,
    Lf,
    Crlf,
}

impl NewlineMode {
    pub fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::None => b"",
            Self::Lf => b"\n",
            Self::Crlf => b"\r\n",
        }
    }
}

impl FromStr for NewlineMode {
    type Err = HwError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "lf" => Ok(Self::Lf),
            "crlf" => Ok(Self::Crlf),
            other => Err(HwError::invalid_input_with_hint(
                format!("unknown newline mode '{other}'"),
                "Expected one of: none, lf, crlf.",
            )),
        }
    }
}

/// Board reset method for `serial reset`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SerialResetMode {
    #[default]
    DtrRts,
    #[serde(rename = "1200-touch")]
    Touch1200,
}

impl FromStr for SerialResetMode {
    type Err = HwError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dtr-rts" | "dtr_rts" => Ok(Self::DtrRts),
            "1200-touch" | "1200_touch" | "touch1200" => Ok(Self::Touch1200),
            other => Err(HwError::invalid_input_with_hint(
                format!("unknown serial reset mode '{other}'"),
                "Expected one of: dtr-rts, 1200-touch.",
            )),
        }
    }
}

/// Target board family for `serial flash`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum BoardFamily {
    #[default]
    Auto,
    Esp32,
    Arduino,
    Rp2040,
    Stm32,
    Uf2,
}

impl FromStr for BoardFamily {
    type Err = HwError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "esp32" => Ok(Self::Esp32),
            "arduino" => Ok(Self::Arduino),
            "rp2040" | "pico" => Ok(Self::Rp2040),
            "stm32" => Ok(Self::Stm32),
            "uf2" => Ok(Self::Uf2),
            other => Err(HwError::invalid_input_with_hint(
                format!("unknown board family '{other}'"),
                "Expected one of: auto, esp32, arduino, rp2040, stm32, uf2.",
            )),
        }
    }
}

/// External or built-in flasher tool selector.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FlashToolKind {
    #[default]
    Auto,
    Esptool,
    Avrdude,
    ProbeRs,
    ArduinoCli,
    DfuUtil,
    Stm32flash,
    Bossac,
    Picotool,
    Uf2,
}

impl FlashToolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Esptool => "esptool",
            Self::Avrdude => "avrdude",
            Self::ProbeRs => "probe-rs",
            Self::ArduinoCli => "arduino-cli",
            Self::DfuUtil => "dfu-util",
            Self::Stm32flash => "stm32flash",
            Self::Bossac => "bossac",
            Self::Picotool => "picotool",
            Self::Uf2 => "uf2",
        }
    }
}

impl fmt::Display for FlashToolKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FlashToolKind {
    type Err = HwError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "esptool" | "esptool.py" => Ok(Self::Esptool),
            "avrdude" => Ok(Self::Avrdude),
            "probe-rs" | "probe_rs" => Ok(Self::ProbeRs),
            "arduino-cli" | "arduino_cli" => Ok(Self::ArduinoCli),
            "dfu-util" | "dfu_util" => Ok(Self::DfuUtil),
            "stm32flash" => Ok(Self::Stm32flash),
            "bossac" => Ok(Self::Bossac),
            "picotool" => Ok(Self::Picotool),
            "uf2" => Ok(Self::Uf2),
            other => Err(HwError::invalid_input_with_hint(
                format!("unknown flash tool '{other}'"),
                "Expected one of: auto, esptool, avrdude, probe-rs, arduino-cli, dfu-util, stm32flash, bossac, picotool, uf2.",
            )),
        }
    }
}

/// Availability report for an external or built-in flasher tool (`hwctl doctor`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FlashToolStatus {
    pub tool: FlashToolKind,
    pub binary: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Request parameters for `serial read`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SerialReadRequest {
    pub port: String,
    pub baud_rate: u32,
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
    pub until_regex: Option<String>,
    pub parse_mode: ParseMode,
    pub timeout_ms: u64,
}

/// Result returned by `serial read`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SerialReadResult {
    pub port: String,
    pub baud_rate: u32,
    pub bytes_read: usize,
    pub raw_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_text: Option<String>,
    pub parsed: ParsedSensorPayload,
    pub stopped_reason: String,
    pub elapsed_ms: u64,
}

/// Request parameters for `serial write`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SerialWriteRequest {
    pub port: String,
    pub baud_rate: u32,
    pub payload: Vec<u8>,
    pub newline: NewlineMode,
    pub timeout_ms: u64,
}

/// Result returned by `serial write`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SerialWriteResult {
    pub dry_run: bool,
    pub port: String,
    pub bytes_written: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Request parameters for `serial query` (atomic write + bounded read).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SerialQueryRequest {
    pub port: String,
    pub baud_rate: u32,
    pub send: Vec<u8>,
    pub newline: NewlineMode,
    pub until_regex: Option<String>,
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
    pub parse_mode: ParseMode,
    pub timeout_ms: u64,
}

/// Result returned by `serial query`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SerialQueryResult {
    pub dry_run: bool,
    pub port: String,
    pub bytes_sent: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<SerialReadResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Request parameters for `serial reset`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SerialResetRequest {
    pub port: String,
    pub mode: SerialResetMode,
    pub timeout_ms: u64,
}

/// Result returned by `serial reset`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SerialResetResult {
    pub dry_run: bool,
    pub port: String,
    pub mode: SerialResetMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Request parameters for `serial flash` / `hwctl flash`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FlashRequest {
    pub target: String,
    pub firmware_path: PathBuf,
    pub board: BoardFamily,
    pub tool: FlashToolKind,
    pub baud_rate: Option<u32>,
    pub fqbn: Option<String>,
    pub chip: Option<String>,
    pub timeout_ms: u64,
}

/// Computed execution plan for flashing firmware (always populated in dry-run and apply).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FlashPlan {
    pub target: String,
    pub firmware_path: PathBuf,
    pub firmware_size_bytes: u64,
    pub firmware_sha256: String,
    pub board: BoardFamily,
    pub tool: FlashToolKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_argv: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uf2_destination: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Result returned by `serial flash`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FlashResult {
    pub dry_run: bool,
    pub plan: FlashPlan,
    pub executed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Trait implemented by `hwctl-serial` (and mock backends in tests).
pub trait SerialBackend: Send + Sync {
    fn list_ports(&self) -> HwResult<Vec<SerialPortInfo>>;

    fn port_info(&self, port_name: &str) -> HwResult<SerialPortInfo> {
        self.list_ports()?
            .into_iter()
            .find(|p| p.port_name.eq_ignore_ascii_case(port_name) || p.id.eq_ignore_ascii_case(port_name))
            .ok_or_else(|| HwError::not_found(format!("serial port '{port_name}' not found")))
    }

    fn read(&self, req: &SerialReadRequest) -> HwResult<SerialReadResult>;
    fn write(&self, req: &SerialWriteRequest, mode: ApplyMode) -> HwResult<SerialWriteResult>;
    fn query(&self, req: &SerialQueryRequest, mode: ApplyMode) -> HwResult<SerialQueryResult>;
    fn reset(&self, req: &SerialResetRequest, mode: ApplyMode) -> HwResult<SerialResetResult>;
    fn flash(&self, req: &FlashRequest, mode: ApplyMode) -> HwResult<FlashResult>;
    fn detect_flash_tools(&self) -> Vec<FlashToolStatus>;
}

// ============================================================================
// USB Backend & DTOs (Slice S3)
// ============================================================================

/// Summary metadata for a discovered USB device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbDeviceInfo {
    pub id: String,
    pub bus_id: String,
    pub device_address: u8,
    pub vid: u16,
    pub pid: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub class_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_vendor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interfaces: Vec<UsbClassDescriptor>,
}

impl UsbDeviceInfo {
    pub fn to_device_summary(&self) -> DeviceSummary {
        let mut metadata = BTreeMap::new();
        metadata.insert("bus_id".to_string(), self.bus_id.clone());
        metadata.insert("device_address".to_string(), self.device_address.to_string());
        metadata.insert("class".to_string(), self.class_name.clone());

        let name = self
            .product
            .clone()
            .or_else(|| self.known_product.clone())
            .unwrap_or_else(|| format!("{:04x}:{:04x}", self.vid, self.pid));

        DeviceSummary {
            id: self.id.clone(),
            kind: DeviceKind::Usb,
            name,
            vendor_id: Some(self.vid),
            product_id: Some(self.pid),
            serial_number: self.serial_number.clone(),
            manufacturer: self.manufacturer.clone().or_else(|| self.known_vendor.clone()),
            address: Some(format!("{}:{:03}", self.bus_id, self.device_address)),
            board_hint: self.board_hint.clone(),
            metadata,
        }
    }
}

/// Endpoint descriptor metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbEndpointInfo {
    pub address: u8,
    pub direction: String,
    pub transfer_type: String,
    pub max_packet_size: u16,
    pub interval: u8,
}

/// Interface descriptor metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbInterfaceInfo {
    pub interface_number: u8,
    pub alternate_setting: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub class_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub endpoints: Vec<UsbEndpointInfo>,
}

/// USB configuration descriptor metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbConfigurationInfo {
    pub configuration_value: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub max_power_ma: u16,
    #[serde(default)]
    pub interfaces: Vec<UsbInterfaceInfo>,
}

/// Detailed USB device report returned by `usb info`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbDeviceDetail {
    pub device: UsbDeviceInfo,
    #[serde(default)]
    pub configurations: Vec<UsbConfigurationInfo>,
}

/// Bus-grouped USB topology node returned by `usb tree`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbBusNode {
    pub bus_id: String,
    pub devices: Vec<UsbDeviceInfo>,
}

/// Request parameters for `usb read`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbReadRequest {
    pub target: String,
    pub interface: u8,
    pub endpoint: u8,
    pub length: usize,
    pub timeout_ms: u64,
}

/// Result returned by `usb read`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbReadResult {
    pub target: String,
    pub interface: u8,
    pub endpoint: u8,
    pub bytes_read: usize,
    pub raw_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utf8_preview: Option<String>,
}

/// Request parameters for `usb write`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbWriteRequest {
    pub target: String,
    pub interface: u8,
    pub endpoint: u8,
    pub payload: Vec<u8>,
    pub allow_system_device: bool,
    pub timeout_ms: u64,
}

/// Result returned by `usb write`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UsbWriteResult {
    pub dry_run: bool,
    pub target: String,
    pub interface: u8,
    pub endpoint: u8,
    pub bytes_written: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Request parameters for `usb control`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbControlRequest {
    pub target: String,
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_out: Option<Vec<u8>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_len: Option<usize>,
    pub allow_system_device: bool,
    pub timeout_ms: u64,
}

/// Result returned by `usb control`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UsbControlResult {
    pub dry_run: bool,
    pub target: String,
    pub direction: String,
    pub bytes_transferred: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_in_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Trait implemented by `hwctl-usb` (and mock backends in tests).
pub trait UsbBackend: Send + Sync {
    fn list_devices(&self) -> HwResult<Vec<UsbDeviceInfo>>;
    fn device_info(&self, target: &str) -> HwResult<UsbDeviceDetail>;
    fn device_tree(&self) -> HwResult<Vec<UsbBusNode>>;
    fn read(&self, req: &UsbReadRequest) -> HwResult<UsbReadResult>;
    fn write(&self, req: &UsbWriteRequest, mode: ApplyMode) -> HwResult<UsbWriteResult>;
    fn control(&self, req: &UsbControlRequest, mode: ApplyMode) -> HwResult<UsbControlResult>;
}

// ============================================================================
// BLE Backend & DTOs (Slice S4)
// ============================================================================

/// Local Bluetooth adapter metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleAdapterInfo {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub powered: Option<bool>,
}

/// Discovered BLE peripheral summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleDeviceInfo {
    pub id: String,
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connectable: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub manufacturer_data: BTreeMap<u16, String>,
}

impl BleDeviceInfo {
    pub fn to_device_summary(&self) -> DeviceSummary {
        let mut metadata = BTreeMap::new();
        if let Some(rssi) = self.rssi {
            metadata.insert("rssi".to_string(), rssi.to_string());
        }
        DeviceSummary {
            id: self.id.clone(),
            kind: DeviceKind::Ble,
            name: self.name.clone().unwrap_or_else(|| self.address.clone()),
            vendor_id: None,
            product_id: None,
            serial_number: None,
            manufacturer: None,
            address: Some(self.address.clone()),
            board_hint: None,
            metadata,
        }
    }
}

/// BLE GATT characteristic metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleCharacteristicInfo {
    pub uuid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub properties: Vec<String>,
}

/// BLE GATT service metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleServiceInfo {
    pub uuid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub primary: bool,
    #[serde(default)]
    pub characteristics: Vec<BleCharacteristicInfo>,
}

/// Detailed BLE device GATT profile returned by `ble info`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleDeviceDetail {
    pub device: BleDeviceInfo,
    #[serde(default)]
    pub services: Vec<BleServiceInfo>,
}

/// Request parameters for `ble scan`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleScanRequest {
    pub timeout_ms: u64,
    pub name_filter: Option<String>,
    pub service_filter: Option<String>,
}

/// Request parameters for `ble read`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleReadRequest {
    pub target: String,
    pub characteristic: String,
    pub timeout_ms: u64,
}

/// Result returned by `ble read`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BleReadResult {
    pub target: String,
    pub characteristic: String,
    pub value: DecodedGattValue,
}

/// Request parameters for `ble subscribe`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleSubscribeRequest {
    pub target: String,
    pub characteristic: String,
    pub max_count: usize,
    pub timeout_ms: u64,
}

/// Single notification event captured during `ble subscribe`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BleNotification {
    pub index: usize,
    pub elapsed_ms: u64,
    pub value: DecodedGattValue,
}

/// Result returned by `ble subscribe`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BleSubscribeResult {
    pub target: String,
    pub characteristic: String,
    pub notifications: Vec<BleNotification>,
    pub stopped_reason: String,
}

/// Request parameters for `ble write`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BleWriteRequest {
    pub target: String,
    pub characteristic: String,
    pub payload: Vec<u8>,
    pub without_response: bool,
    pub timeout_ms: u64,
}

/// Result returned by `ble write`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BleWriteResult {
    pub dry_run: bool,
    pub target: String,
    pub characteristic: String,
    pub bytes_written: usize,
    pub without_response: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Async trait implemented by `hwctl-ble` (and mock backends in tests).
#[async_trait]
pub trait BleBackend: Send + Sync {
    async fn list_adapters(&self) -> HwResult<Vec<BleAdapterInfo>>;
    async fn scan(&self, req: &BleScanRequest) -> HwResult<Vec<BleDeviceInfo>>;
    async fn device_info(&self, target: &str, timeout_ms: u64) -> HwResult<BleDeviceDetail>;
    async fn read_characteristic(&self, req: &BleReadRequest) -> HwResult<BleReadResult>;
    async fn subscribe(&self, req: &BleSubscribeRequest) -> HwResult<BleSubscribeResult>;
    async fn write_characteristic(
        &self,
        req: &BleWriteRequest,
        mode: ApplyMode,
    ) -> HwResult<BleWriteResult>;
}

// ============================================================================
// Printer Backend & DTOs (Slice S5)
// ============================================================================

/// Supported printer / label command languages.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum PrinterLanguage {
    #[default]
    Raw,
    Text,
    Zpl,
    Tspl,
    #[serde(rename = "escpos")]
    EscPos,
}

impl PrinterLanguage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Text => "text",
            Self::Zpl => "zpl",
            Self::Tspl => "tspl",
            Self::EscPos => "escpos",
        }
    }
}

impl fmt::Display for PrinterLanguage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PrinterLanguage {
    type Err = HwError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "raw" => Ok(Self::Raw),
            "text" | "txt" | "plain" => Ok(Self::Text),
            "zpl" | "zpl2" | "zplii" => Ok(Self::Zpl),
            "tspl" | "tspl2" => Ok(Self::Tspl),
            "escpos" | "esc-pos" | "esc_pos" => Ok(Self::EscPos),
            other => Err(HwError::invalid_input_with_hint(
                format!("unknown printer language '{other}'"),
                "Expected one of: raw, text, zpl, tspl, escpos.",
            )),
        }
    }
}

/// OS print queue metadata returned by `printer list`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrinterInfo {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    pub status: String,
    pub is_default: bool,
    pub is_shared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

impl PrinterInfo {
    pub fn to_device_summary(&self) -> DeviceSummary {
        let mut metadata = BTreeMap::new();
        metadata.insert("status".to_string(), self.status.clone());
        if self.is_default {
            metadata.insert("default".to_string(), "true".to_string());
        }
        if let Some(ref driver) = self.driver {
            metadata.insert("driver".to_string(), driver.clone());
        }
        DeviceSummary {
            id: self.id.clone(),
            kind: DeviceKind::Printer,
            name: self.name.clone(),
            vendor_id: None,
            product_id: None,
            serial_number: None,
            manufacturer: None,
            address: self.port.clone(),
            board_hint: None,
            metadata,
        }
    }
}

/// Detailed queue status returned by `printer status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrinterStatus {
    pub name: String,
    pub state: String,
    pub ready: bool,
    pub jobs_queued: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_flags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
}

/// Queued print job metadata returned by `printer jobs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrintJobInfo {
    pub job_id: u32,
    pub printer: String,
    pub document: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub pages_printed: u32,
    pub total_pages: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// Request parameters for `printer print`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrintRequest {
    pub target: String,
    pub language: PrinterLanguage,
    pub payload: Vec<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_name: Option<String>,
    pub copies: u32,
}

/// Request parameters for `printer label` / `hwctl label`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LabelRequest {
    pub target: String,
    pub language: PrinterLanguage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub barcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr: Option<String>,
    pub width_mm: u32,
    pub height_mm: u32,
    pub copies: u32,
    pub cut: bool,
}

/// Result returned by `printer print` and `printer label`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PrintResult {
    pub dry_run: bool,
    pub target: String,
    pub transport: String,
    pub language: PrinterLanguage,
    pub bytes_sent: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Request parameters for `printer cancel`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CancelJobRequest {
    pub target: String,
    pub job_id: u32,
}

/// Result returned by `printer cancel`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CancelJobResult {
    pub dry_run: bool,
    pub target: String,
    pub job_id: u32,
    pub cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ActionPreview>,
}

/// Trait implemented by `hwctl-printer` (and mock backends in tests).
pub trait PrinterBackend: Send + Sync {
    fn list_printers(&self) -> HwResult<Vec<PrinterInfo>>;
    fn status(&self, target: &str) -> HwResult<PrinterStatus>;
    fn jobs(&self, target: &str) -> HwResult<Vec<PrintJobInfo>>;
    fn print(&self, req: &PrintRequest, mode: ApplyMode) -> HwResult<PrintResult>;
    fn print_label(&self, req: &LabelRequest, mode: ApplyMode) -> HwResult<PrintResult>;
    fn cancel_job(&self, req: &CancelJobRequest, mode: ApplyMode) -> HwResult<CancelJobResult>;
}
