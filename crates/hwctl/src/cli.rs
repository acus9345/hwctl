//! `clap` command-line definitions and argument parsers for `hwctl`.

use std::fs;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use hwctl_core::device::DeviceKind;
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::safety::{
    decode_base64_bytes, decode_hex_bytes, ApplyMode, DEFAULT_BLE_SUBSCRIBE_TIMEOUT_MS,
    DEFAULT_BLE_TIMEOUT_MS, DEFAULT_FLASH_TIMEOUT_MS, DEFAULT_IO_TIMEOUT_MS,
};
use hwctl_core::sensor::ParseMode;
use hwctl_core::traits::{
    BoardFamily, FlashToolKind, NewlineMode, PrinterLanguage, SerialResetMode,
};

#[derive(Debug, Parser)]
#[command(
    name = "hwctl",
    version,
    about = "Hardware & devices CLI and MCP server for serial, USB, BLE, and printers"
)]
pub struct Cli {
    /// Emit structured JSON envelope on stdout (or set HWCTL_JSON=1)
    #[arg(
        long,
        global = true,
        env = "HWCTL_JSON",
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    pub json: bool,

    /// Path to config file (defaults to ~/.hwctl/config.toml or HWCTL_CONFIG)
    #[arg(long, global = true, env = "HWCTL_CONFIG")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// List connected hardware across subsystems
    List(ListArgs),

    /// Check serial ports, USB devices, BLE adapters, printers, and flash tools
    Doctor,

    /// Manage device aliases in config.toml
    Alias {
        #[command(subcommand)]
        action: AliasCommands,
    },

    /// Serial port discovery, sensor reading, writes, resets, and flashing
    Serial {
        #[command(subcommand)]
        action: SerialCommands,
    },

    /// Flash firmware to a board (shortcut for `hwctl serial flash`)
    Flash(SerialFlashArgs),

    /// Pure-Rust USB device inspection and safety-gated transfers
    Usb {
        #[command(subcommand)]
        action: UsbCommands,
    },

    /// Bluetooth LE adapters, scanning, GATT inspection, reads, subscriptions, and writes
    Ble {
        #[command(subcommand)]
        action: BleCommands,
    },

    /// OS print spooler queues, direct TCP:9100 / file:// printing, and label composition
    Printer {
        #[command(subcommand)]
        action: PrinterCommands,
    },

    /// Print a label (shortcut for `hwctl printer label`)
    Label(PrinterLabelArgs),

    /// Run JSON-RPC 2.0 MCP server over stdin/stdout
    Mcp,
}

/// Shared dry-run vs apply flags for every mutating command.
#[derive(Debug, Clone, Copy, Args, Default)]
pub struct ApplyFlags {
    /// Execute the mutating action instead of returning a dry-run preview
    #[arg(long)]
    pub apply: bool,

    /// Alias for --apply
    #[arg(long)]
    pub confirm: bool,
}

impl ApplyFlags {
    pub fn mode(self) -> ApplyMode {
        ApplyMode::from_flags(self.apply, self.confirm)
    }
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Filter by hardware kind (serial, usb, ble, printer)
    #[arg(long)]
    pub kind: Option<DeviceKind>,
}

#[derive(Debug, Subcommand)]
pub enum AliasCommands {
    /// List configured device aliases
    List,
    /// Save or update a device alias
    Set {
        /// Short alias name (ASCII alphanumeric, '-', '_', '.')
        name: String,
        /// Target device ID, name, port, or transport URI
        target: String,
    },
    /// Remove a device alias
    Remove {
        /// Alias name to delete
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SerialCommands {
    /// List available serial ports
    List,
    /// Show metadata for a serial port
    Info {
        /// Port name, canonical ID, alias, or substring
        target: String,
    },
    /// Read bounded sensor/line output from a serial port
    Read(SerialReadArgs),
    /// Write bytes or text to a serial port (dry-run by default)
    Write(SerialWriteArgs),
    /// Send a command and read a bounded response (dry-run by default)
    Query(SerialQueryArgs),
    /// Pulse DTR/RTS or perform a 1200-baud bootloader touch (dry-run by default)
    Reset(SerialResetArgs),
    /// Flash firmware via external flasher or UF2 bootloader drive (dry-run by default)
    Flash(SerialFlashArgs),
}

#[derive(Debug, Args)]
pub struct SerialReadArgs {
    pub target: String,
    #[arg(long, default_value_t = 115_200)]
    pub baud: u32,
    #[arg(long)]
    pub lines: Option<usize>,
    #[arg(long)]
    pub bytes: Option<usize>,
    #[arg(long)]
    pub until: Option<String>,
    #[arg(long, default_value = "auto")]
    pub parse: ParseMode,
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct SerialWriteArgs {
    pub target: String,
    #[arg(long, conflicts_with_all = ["hex", "file"])]
    pub utf8: Option<String>,
    #[arg(long, conflicts_with_all = ["utf8", "file"])]
    pub hex: Option<String>,
    #[arg(long, conflicts_with_all = ["utf8", "hex"])]
    pub file: Option<PathBuf>,
    #[arg(long, default_value_t = 115_200)]
    pub baud: u32,
    #[arg(long, default_value = "none")]
    pub newline: NewlineMode,
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Args)]
pub struct SerialQueryArgs {
    pub target: String,
    #[arg(long)]
    pub send: String,
    #[arg(long, default_value = "lf")]
    pub newline: NewlineMode,
    #[arg(long)]
    pub until: Option<String>,
    #[arg(long)]
    pub lines: Option<usize>,
    #[arg(long)]
    pub bytes: Option<usize>,
    #[arg(long, default_value = "auto")]
    pub parse: ParseMode,
    #[arg(long, default_value_t = 115_200)]
    pub baud: u32,
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Args)]
pub struct SerialResetArgs {
    pub target: String,
    #[arg(long, default_value = "dtr-rts")]
    pub mode: SerialResetMode,
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Args)]
pub struct SerialFlashArgs {
    pub target: String,
    #[arg(long)]
    pub firmware: PathBuf,
    #[arg(long, default_value = "auto")]
    pub board: BoardFamily,
    #[arg(long, default_value = "auto")]
    pub tool: FlashToolKind,
    #[arg(long)]
    pub baud: Option<u32>,
    #[arg(long)]
    pub fqbn: Option<String>,
    #[arg(long)]
    pub chip: Option<String>,
    #[arg(long, default_value_t = DEFAULT_FLASH_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Subcommand)]
pub enum UsbCommands {
    /// List connected USB devices
    List,
    /// Show full configuration, interface, and endpoint descriptors
    Info { target: String },
    /// Show USB devices grouped by bus
    Tree,
    /// Perform a bounded IN read on a USB endpoint
    Read(UsbReadArgs),
    /// Perform a safety-gated OUT write on a USB endpoint (dry-run by default)
    Write(UsbWriteArgs),
    /// Perform a safety-gated USB control transfer (dry-run by default)
    Control(UsbControlArgs),
}

#[derive(Debug, Args)]
pub struct UsbReadArgs {
    pub target: String,
    #[arg(long)]
    pub interface: u8,
    #[arg(long, value_parser = parse_hex_u8)]
    pub endpoint: u8,
    #[arg(long)]
    pub len: usize,
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct UsbWriteArgs {
    pub target: String,
    #[arg(long)]
    pub interface: u8,
    #[arg(long, value_parser = parse_hex_u8)]
    pub endpoint: u8,
    #[arg(long, conflicts_with_all = ["utf8", "file"])]
    pub hex: Option<String>,
    #[arg(long, conflicts_with_all = ["hex", "file"])]
    pub utf8: Option<String>,
    #[arg(long, conflicts_with_all = ["hex", "utf8"])]
    pub file: Option<PathBuf>,
    #[arg(long)]
    pub allow_system_device: bool,
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Args)]
pub struct UsbControlArgs {
    pub target: String,
    #[arg(long, value_parser = parse_hex_u8)]
    pub request_type: u8,
    #[arg(long, value_parser = parse_hex_u8)]
    pub request: u8,
    #[arg(long, value_parser = parse_hex_u16)]
    pub value: u16,
    #[arg(long, value_parser = parse_hex_u16)]
    pub index: u16,
    #[arg(long, conflicts_with = "hex")]
    pub len: Option<usize>,
    #[arg(long, conflicts_with = "len")]
    pub hex: Option<String>,
    #[arg(long)]
    pub allow_system_device: bool,
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Subcommand)]
pub enum BleCommands {
    /// List local Bluetooth adapters
    Adapters,
    /// Scan for nearby BLE peripherals
    Scan(BleScanArgs),
    /// Connect and inspect GATT services and characteristics
    Info(BleInfoArgs),
    /// Read and decode a GATT characteristic
    Read(BleReadArgs),
    /// Subscribe to bounded GATT notifications
    Subscribe(BleSubscribeArgs),
    /// Write bytes to a GATT characteristic (dry-run by default)
    Write(BleWriteArgs),
}

#[derive(Debug, Args)]
pub struct BleScanArgs {
    #[arg(long, default_value_t = DEFAULT_IO_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub service: Option<String>,
}

#[derive(Debug, Args)]
pub struct BleInfoArgs {
    pub target: String,
    #[arg(long, default_value_t = DEFAULT_BLE_TIMEOUT_MS)]
    pub timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct BleReadArgs {
    pub target: String,
    #[arg(long = "char")]
    pub characteristic: String,
    #[arg(long, default_value_t = DEFAULT_BLE_TIMEOUT_MS)]
    pub timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct BleSubscribeArgs {
    pub target: String,
    #[arg(long = "char")]
    pub characteristic: String,
    #[arg(long, default_value_t = 10)]
    pub count: usize,
    #[arg(long, default_value_t = DEFAULT_BLE_SUBSCRIBE_TIMEOUT_MS)]
    pub timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct BleWriteArgs {
    pub target: String,
    #[arg(long = "char")]
    pub characteristic: String,
    #[arg(long, conflicts_with_all = ["hex", "base64"])]
    pub utf8: Option<String>,
    #[arg(long, conflicts_with_all = ["utf8", "base64"])]
    pub hex: Option<String>,
    #[arg(long, conflicts_with_all = ["utf8", "hex"])]
    pub base64: Option<String>,
    #[arg(long)]
    pub without_response: bool,
    #[arg(long, default_value_t = DEFAULT_BLE_TIMEOUT_MS)]
    pub timeout_ms: u64,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Subcommand)]
pub enum PrinterCommands {
    /// List OS print queues
    List,
    /// Show status for an OS printer, tcp://host:port, or file://path target
    Status { target: String },
    /// List queued print jobs for an OS printer
    Jobs { target: String },
    /// Send raw/text/label bytes to a printer target (dry-run by default)
    Print(PrinterPrintArgs),
    /// Compose and print a ZPL, TSPL, ESC/POS, or text label (dry-run by default)
    Label(PrinterLabelArgs),
    /// Cancel a queued print job on an OS printer (dry-run by default)
    Cancel(PrinterCancelArgs),
}

#[derive(Debug, Args)]
pub struct PrinterPrintArgs {
    pub target: String,
    #[arg(long, conflicts_with_all = ["file", "hex"])]
    pub text: Option<String>,
    #[arg(long, conflicts_with_all = ["text", "hex"])]
    pub file: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["text", "file"])]
    pub hex: Option<String>,
    #[arg(long, default_value = "raw")]
    pub lang: PrinterLanguage,
    #[arg(long, default_value_t = 1)]
    pub copies: u32,
    #[arg(long)]
    pub document_name: Option<String>,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Args)]
pub struct PrinterLabelArgs {
    pub target: String,
    #[arg(long, default_value = "zpl")]
    pub lang: PrinterLanguage,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long = "text")]
    pub text: Vec<String>,
    #[arg(long)]
    pub barcode: Option<String>,
    #[arg(long)]
    pub qr: Option<String>,
    #[arg(long, default_value_t = 50)]
    pub width_mm: u32,
    #[arg(long, default_value_t = 30)]
    pub height_mm: u32,
    #[arg(long, default_value_t = 1)]
    pub copies: u32,
    #[arg(long)]
    pub cut: bool,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

#[derive(Debug, Args)]
pub struct PrinterCancelArgs {
    pub target: String,
    #[arg(long)]
    pub job_id: u32,
    #[command(flatten)]
    pub apply: ApplyFlags,
}

/// Parse a hex byte (`0x81`, `81`, `01`) for USB endpoint / request flags.
pub fn parse_hex_u8(raw: &str) -> Result<u8, String> {
    let trimmed = raw.trim();
    let hex_body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u8::from_str_radix(hex_body, 16)
        .map_err(|_| format!("invalid hex byte '{raw}' (expected e.g. 0x81 or 81)"))
}

/// Parse a hex 16-bit integer (`0x0100`, `0100`) for USB control transfer flags.
pub fn parse_hex_u16(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    let hex_body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u16::from_str_radix(hex_body, 16)
        .map_err(|_| format!("invalid hex u16 '{raw}' (expected e.g. 0x0100 or 0100)"))
}

/// Maximum file size accepted for `--file` payload flags (64 MiB).
const MAX_PAYLOAD_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn read_bounded_file(path: &PathBuf) -> HwResult<Vec<u8>> {
    let meta = fs::metadata(path).map_err(|e| {
        HwError::io(format!("failed to stat payload file '{}': {e}", path.display()))
    })?;
    if meta.len() > MAX_PAYLOAD_FILE_BYTES {
        return Err(HwError::invalid_input_with_hint(
            format!(
                "payload file '{}' ({} bytes) exceeds {} byte limit",
                path.display(),
                meta.len(),
                MAX_PAYLOAD_FILE_BYTES
            ),
            "Pass a smaller payload file.",
        ));
    }
    fs::read(path).map_err(|e| {
        HwError::io(format!("failed to read payload file '{}': {e}", path.display()))
    })
}

/// Resolve payload bytes from `--utf8`, `--hex`, or `--file`.
pub fn resolve_utf8_hex_file(
    utf8: Option<&str>,
    hex_str: Option<&str>,
    file: Option<&PathBuf>,
) -> HwResult<Vec<u8>> {
    match (utf8, hex_str, file) {
        (Some(s), None, None) => Ok(s.as_bytes().to_vec()),
        (None, Some(h), None) => decode_hex_bytes(h),
        (None, None, Some(path)) => read_bounded_file(path),
        _ => Err(HwError::invalid_input_with_hint(
            "payload source required",
            "Specify exactly one of --utf8, --hex, or --file.",
        )),
    }
}

/// Resolve payload bytes from `--utf8`, `--hex`, or `--base64`.
pub fn resolve_utf8_hex_base64(
    utf8: Option<&str>,
    hex_str: Option<&str>,
    b64: Option<&str>,
) -> HwResult<Vec<u8>> {
    match (utf8, hex_str, b64) {
        (Some(s), None, None) => Ok(s.as_bytes().to_vec()),
        (None, Some(h), None) => decode_hex_bytes(h),
        (None, None, Some(b)) => decode_base64_bytes(b),
        _ => Err(HwError::invalid_input_with_hint(
            "payload source required",
            "Specify exactly one of --utf8, --hex, or --base64.",
        )),
    }
}

/// Resolve payload bytes from `--text`, `--file`, or `--hex`.
pub fn resolve_text_file_hex(
    text: Option<&str>,
    file: Option<&PathBuf>,
    hex_str: Option<&str>,
) -> HwResult<Vec<u8>> {
    match (text, file, hex_str) {
        (Some(s), None, None) => Ok(s.as_bytes().to_vec()),
        (None, Some(path), None) => read_bounded_file(path),
        (None, None, Some(h)) => decode_hex_bytes(h),
        _ => Err(HwError::invalid_input_with_hint(
            "print payload required",
            "Specify exactly one of --text, --file, or --hex.",
        )),
    }
}
