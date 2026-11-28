//! Serial port transport abstraction and `serialport`-backed implementation.
//!
//! Separating [`SerialTransport`] and [`SerialStream`] from the OS driver lets
//! unit tests exercise discovery, bounded reads, writes, atomic queries, and
//! DTR/RTS or 1200-baud resets deterministically without touching real hardware.

use std::io;
use std::time::Duration;

use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::traits::SerialPortKind;

/// Raw port descriptor returned by a [`SerialTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPortInfo {
    pub port_name: String,
    pub port_kind: SerialPortKind,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub serial_number: Option<String>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
}

/// Strip an optional `serial:` canonical prefix and surrounding whitespace.
pub fn normalize_port_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("serial:") {
        trimmed[7..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// An opened serial port stream supporting bounded I/O and control lines.
pub trait SerialStream: Send {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
    fn set_timeout(&mut self, timeout: Duration) -> HwResult<()>;
    fn set_baud_rate(&mut self, baud_rate: u32) -> HwResult<()>;
    fn set_dtr(&mut self, level: bool) -> HwResult<()>;
    fn set_rts(&mut self, level: bool) -> HwResult<()>;
}

/// Factory for enumerating and opening serial ports.
pub trait SerialTransport: Send + Sync {
    fn available_ports(&self) -> HwResult<Vec<RawPortInfo>>;
    fn open(
        &self,
        port_name: &str,
        baud_rate: u32,
        timeout: Duration,
    ) -> HwResult<Box<dyn SerialStream>>;
}

/// Production [`SerialTransport`] backed by the pure-Rust `serialport` crate.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSerialTransport;

struct SystemSerialStream {
    inner: Box<dyn serialport::SerialPort>,
}

impl SerialStream for SystemSerialStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut *self.inner, buf)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut *self.inner, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut *self.inner)
    }

    fn set_timeout(&mut self, timeout: Duration) -> HwResult<()> {
        self.inner
            .set_timeout(timeout)
            .map_err(|e| map_serialport_err("set_timeout", e))
    }

    fn set_baud_rate(&mut self, baud_rate: u32) -> HwResult<()> {
        self.inner
            .set_baud_rate(baud_rate)
            .map_err(|e| map_serialport_err("set_baud_rate", e))
    }

    fn set_dtr(&mut self, level: bool) -> HwResult<()> {
        self.inner
            .write_data_terminal_ready(level)
            .map_err(|e| map_serialport_err("set_dtr", e))
    }

    fn set_rts(&mut self, level: bool) -> HwResult<()> {
        self.inner
            .write_request_to_send(level)
            .map_err(|e| map_serialport_err("set_rts", e))
    }
}

impl SerialTransport for SystemSerialTransport {
    fn available_ports(&self) -> HwResult<Vec<RawPortInfo>> {
        let ports = serialport::available_ports()
            .map_err(|e| map_serialport_err("available_ports", e))?;
        Ok(ports.into_iter().map(convert_port_info).collect())
    }

    fn open(
        &self,
        port_name: &str,
        baud_rate: u32,
        timeout: Duration,
    ) -> HwResult<Box<dyn SerialStream>> {
        let normalized = normalize_port_name(port_name);
        if normalized.is_empty() {
            return Err(HwError::invalid_input("serial port name cannot be empty"));
        }

        let port = serialport::new(&normalized, baud_rate)
            .timeout(timeout)
            .open()
            .map_err(|e| map_open_err(&normalized, e))?;

        Ok(Box::new(SystemSerialStream { inner: port }))
    }
}

fn convert_port_info(info: serialport::SerialPortInfo) -> RawPortInfo {
    match info.port_type {
        serialport::SerialPortType::UsbPort(usb) => RawPortInfo {
            port_name: info.port_name,
            port_kind: SerialPortKind::Usb,
            vid: Some(usb.vid),
            pid: Some(usb.pid),
            serial_number: non_empty(usb.serial_number),
            manufacturer: non_empty(usb.manufacturer),
            product: non_empty(usb.product),
        },
        serialport::SerialPortType::BluetoothPort => RawPortInfo {
            port_name: info.port_name,
            port_kind: SerialPortKind::Bluetooth,
            vid: None,
            pid: None,
            serial_number: None,
            manufacturer: None,
            product: None,
        },
        serialport::SerialPortType::PciPort => RawPortInfo {
            port_name: info.port_name,
            port_kind: SerialPortKind::Pci,
            vid: None,
            pid: None,
            serial_number: None,
            manufacturer: None,
            product: None,
        },
        serialport::SerialPortType::Unknown => RawPortInfo {
            port_name: info.port_name,
            port_kind: SerialPortKind::Unknown,
            vid: None,
            pid: None,
            serial_number: None,
            manufacturer: None,
            product: None,
        },
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn map_open_err(port_name: &str, err: serialport::Error) -> HwError {
    match err.kind() {
        serialport::ErrorKind::NoDevice => HwError::not_found_with_hint(
            format!("serial port '{port_name}' not found: {}", err.description),
            "Run `hwctl serial list` to inspect available serial ports.",
        ),
        serialport::ErrorKind::InvalidInput => HwError::invalid_input(format!(
            "invalid serial port configuration for '{port_name}': {}",
            err.description
        )),
        serialport::ErrorKind::Io(io::ErrorKind::NotFound) => HwError::not_found_with_hint(
            format!("serial port '{port_name}' not found: {}", err.description),
            "Run `hwctl serial list` to inspect available serial ports.",
        ),
        serialport::ErrorKind::Io(io::ErrorKind::PermissionDenied) => HwError::backend_with_hint(
            "serial",
            format!("permission denied opening '{port_name}': {}", err.description),
            "Ensure no other terminal/IDE holds the port open and that your user has serial port permissions.",
        ),
        _ => HwError::backend(
            "serial",
            format!("failed to open serial port '{port_name}': {}", err.description),
        ),
    }
}

fn map_serialport_err(op: &str, err: serialport::Error) -> HwError {
    match err.kind() {
        serialport::ErrorKind::NoDevice => {
            HwError::not_found(format!("serial device disconnected during {op}: {}", err.description))
        }
        serialport::ErrorKind::InvalidInput => {
            HwError::invalid_input(format!("invalid input during {op}: {}", err.description))
        }
        _ => HwError::backend("serial", format!("{op} failed: {}", err.description)),
    }
}
