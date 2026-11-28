//! Direct printer transports (`tcp://host[:port]` and `file://path`) and target parsing.

use std::io::Write as _;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hwctl_core::envelope::{HwError, HwResult};
use tempfile::NamedTempFile;

/// Default TCP port for raw JetDirect / AppSocket network printers.
pub const DEFAULT_TCP_PRINTER_PORT: u16 = 9100;

/// Parsed destination target for printer commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrinterTarget {
    /// Raw TCP socket transport (`tcp://host[:port]`, default port 9100).
    Tcp { host: String, port: u16 },
    /// Atomic local file sink (`file://path`), ideal for dry-run verification & testing.
    File { path: PathBuf },
    /// OS print spooler queue (Windows Print Spooler or CUPS).
    Spooler { selector: String },
}

impl PrinterTarget {
    /// Parse a target string into a direct transport (`tcp://`, `file://`) or OS spooler selector.
    pub fn parse(raw: &str) -> HwResult<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(HwError::invalid_input_with_hint(
                "printer target cannot be empty",
                "Pass a printer queue name, `printer:<name>`, `tcp://host[:9100]`, or `file://<path>`.",
            ));
        }

        if let Some(rest) = strip_scheme_ascii_ci(trimmed, "tcp://") {
            return parse_tcp_target(rest);
        }

        if let Some(rest) = strip_scheme_ascii_ci(trimmed, "file://") {
            return parse_file_target(rest);
        }

        Ok(Self::Spooler {
            selector: trimmed.to_string(),
        })
    }

    /// Canonical display string for direct targets, or original selector for spooler targets.
    pub fn display_target(&self) -> String {
        match self {
            Self::Tcp { host, port } => {
                if host.contains(':') {
                    format!("tcp://[{host}]:{port}")
                } else {
                    format!("tcp://{host}:{port}")
                }
            }
            Self::File { path } => format!("file://{}", path.display()),
            Self::Spooler { selector } => selector.clone(),
        }
    }
}

fn strip_scheme_ascii_ci<'a>(input: &'a str, scheme: &str) -> Option<&'a str> {
    if input.len() >= scheme.len() && input[..scheme.len()].eq_ignore_ascii_case(scheme) {
        Some(&input[scheme.len()..])
    } else {
        None
    }
}

fn parse_tcp_target(authority: &str) -> HwResult<PrinterTarget> {
    let trimmed = authority.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(HwError::invalid_input_with_hint(
            "tcp:// target requires a host",
            "Use `tcp://<host>` (defaults to port 9100) or `tcp://<host>:<port>`.",
        ));
    }
    if trimmed.contains('/') || trimmed.chars().any(char::is_whitespace) {
        return Err(HwError::invalid_input_with_hint(
            format!("invalid tcp:// target '{authority}'"),
            "Use `tcp://<host>` or `tcp://<host>:<port>` without paths or spaces.",
        ));
    }

    let (host, port) = if let Some(rest) = trimmed.strip_prefix('[') {
        // IPv6 literal: [::1] or [::1]:9100
        let (addr, tail) = rest.split_once(']').ok_or_else(|| {
            HwError::invalid_input_with_hint(
                format!("unclosed IPv6 bracket in tcp://{authority}"),
                "Format IPv6 targets as `tcp://[::1]:9100`.",
            )
        })?;
        if addr.is_empty() {
            return Err(HwError::invalid_input("empty IPv6 address in tcp:// target"));
        }
        let port = if tail.is_empty() {
            DEFAULT_TCP_PRINTER_PORT
        } else if let Some(port_str) = tail.strip_prefix(':') {
            parse_port(port_str)?
        } else {
            return Err(HwError::invalid_input_with_hint(
                format!("unexpected suffix '{tail}' after IPv6 address"),
                "Format IPv6 targets as `tcp://[::1]:9100`.",
            ));
        };
        (addr.to_string(), port)
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        // Distinguish host:port from an unbracketed IPv6 literal.
        if h.contains(':') {
            return Err(HwError::invalid_input_with_hint(
                format!("IPv6 address must be enclosed in brackets: 'tcp://{authority}'"),
                "Format IPv6 targets as `tcp://[::1]:9100`.",
            ));
        }
        if h.is_empty() {
            return Err(HwError::invalid_input("missing host in tcp:// target"));
        }
        (h.to_string(), parse_port(p)?)
    } else {
        (trimmed.to_string(), DEFAULT_TCP_PRINTER_PORT)
    };

    Ok(PrinterTarget::Tcp { host, port })
}

fn parse_port(raw: &str) -> HwResult<u16> {
    let port: u16 = raw.parse().map_err(|_| {
        HwError::invalid_input_with_hint(
            format!("invalid TCP port '{raw}'"),
            "Provide a port number between 1 and 65535 (default: 9100).",
        )
    })?;
    if port == 0 {
        return Err(HwError::invalid_input_with_hint(
            "TCP port cannot be 0",
            "Provide a port number between 1 and 65535 (default: 9100).",
        ));
    }
    Ok(port)
}

fn parse_file_target(raw_path: &str) -> HwResult<PrinterTarget> {
    if raw_path.contains('\0') {
        return Err(HwError::invalid_input(
            "file:// path cannot contain NUL bytes",
        ));
    }

    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(HwError::invalid_input_with_hint(
            "file:// target requires a destination path",
            "Example: `file://label.zpl` or `file:///C:/temp/label.zpl`.",
        ));
    }

    // Handle standard RFC 8089 Windows file URIs like `file:///C:/dir/out.zpl`
    // and `file://localhost/C:/dir/out.zpl`.
    let without_host = trimmed
        .strip_prefix("localhost/")
        .or_else(|| trimmed.strip_prefix("LOCALHOST/"))
        .unwrap_or(trimmed);

    let normalized = strip_leading_slash_for_windows_drive(without_host);
    let decoded = percent_decode_path(normalized)?;
    let path = PathBuf::from(&decoded);

    if path.as_os_str().is_empty() {
        return Err(HwError::invalid_input("file:// path resolved to empty"));
    }
    if path.is_dir() {
        return Err(HwError::invalid_input_with_hint(
            format!("file:// target '{}' is a directory", path.display()),
            "Specify a file path, not a directory.",
        ));
    }

    Ok(PrinterTarget::File { path })
}

fn strip_leading_slash_for_windows_drive(input: &str) -> &str {
    let bytes = input.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        &input[1..]
    } else {
        input
    }
}

fn percent_decode_path(input: &str) -> HwResult<String> {
    if !input.contains('%') {
        return Ok(input.to_string());
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                let val = (hi << 4) | lo;
                if val == 0 {
                    return Err(HwError::invalid_input(
                        "file:// path cannot contain percent-encoded NUL bytes",
                    ));
                }
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|_| {
        HwError::invalid_input_with_hint(
            format!("file:// path '{input}' is not valid UTF-8 after percent-decoding"),
            "Use UTF-8 characters in the file:// path.",
        )
    })
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Validate that a `file://` destination's parent directory exists and is writable-ready.
pub fn validate_file_destination(path: &Path) -> HwResult<PathBuf> {
    if path.is_dir() {
        return Err(HwError::invalid_input_with_hint(
            format!("file:// target '{}' is a directory", path.display()),
            "Specify a file path, not a directory.",
        ));
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    if !parent.exists() {
        return Err(HwError::not_found_with_hint(
            format!(
                "parent directory '{}' does not exist for target '{}'",
                parent.display(),
                path.display()
            ),
            "Create the parent directory first or pass a path inside an existing directory.",
        ));
    }
    Ok(parent)
}

/// Atomically write `payload` to `path` via a temp file in the same directory.
pub fn write_file_atomic(path: &Path, payload: &[u8]) -> HwResult<usize> {
    let parent = validate_file_destination(path)?;
    let mut tmp = NamedTempFile::new_in(&parent).map_err(|err| HwError::Io {
        message: format!(
            "failed to create temp file in '{}' for '{}': {err}",
            parent.display(),
            path.display()
        ),
        source: Some(err),
    })?;

    tmp.write_all(payload).map_err(|err| HwError::Io {
        message: format!("failed to write payload to temp file for '{}': {err}", path.display()),
        source: Some(err),
    })?;
    tmp.flush().map_err(|err| HwError::Io {
        message: format!("failed to flush temp file for '{}': {err}", path.display()),
        source: Some(err),
    })?;

    tmp.persist(path).map_err(|err| HwError::Io {
        message: format!(
            "failed to atomically persist '{}' : {}",
            path.display(),
            err.error
        ),
        source: Some(err.error),
    })?;

    Ok(payload.len())
}

/// Resolve a TCP host/port into socket addresses.
fn resolve_tcp_addrs(host: &str, port: u16) -> HwResult<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| {
            HwError::backend_with_hint(
                "printer",
                format!("failed to resolve tcp://{host}:{port}: {err}"),
                "Verify the printer hostname/IP address and network connectivity.",
            )
        })?
        .collect();

    if addrs.is_empty() {
        return Err(HwError::not_found_with_hint(
            format!("no socket addresses resolved for tcp://{host}:{port}"),
            "Verify the printer hostname or IP address.",
        ));
    }
    Ok(addrs)
}

/// Connect to a TCP printer endpoint with a bounded timeout.
fn connect_tcp_bounded(host: &str, port: u16, timeout: Duration) -> HwResult<TcpStream> {
    let addrs = resolve_tcp_addrs(host, port)?;
    let mut last_err: Option<std::io::Error> = None;

    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                let _ = stream.set_write_timeout(Some(timeout));
                let _ = stream.set_read_timeout(Some(timeout));
                return Ok(stream);
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    let err = last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotConnected, "unable to connect")
    });
    if err.kind() == std::io::ErrorKind::TimedOut {
        return Err(HwError::timeout(
            format!("tcp://{host}:{port} connect"),
            timeout.as_millis() as u64,
        ));
    }
    Err(HwError::Io {
        message: format!("failed to connect to tcp://{host}:{port}: {err}"),
        source: Some(err),
    })
}

/// Send raw bytes to a `tcp://host:port` printer with bounded connect/write timeouts.
pub fn send_tcp_raw(host: &str, port: u16, payload: &[u8], timeout: Duration) -> HwResult<usize> {
    let mut stream = connect_tcp_bounded(host, port, timeout)?;
    stream.write_all(payload).map_err(|err| {
        if err.kind() == std::io::ErrorKind::TimedOut
            || err.kind() == std::io::ErrorKind::WouldBlock
        {
            HwError::timeout(
                format!("tcp://{host}:{port} write"),
                timeout.as_millis() as u64,
            )
        } else {
            HwError::Io {
                message: format!("failed writing to tcp://{host}:{port}: {err}"),
                source: Some(err),
            }
        }
    })?;
    stream.flush().map_err(|err| HwError::Io {
        message: format!("failed flushing tcp://{host}:{port}: {err}"),
        source: Some(err),
    })?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Ok(payload.len())
}

/// Read-only TCP reachability probe (connects and immediately closes without writing any bytes).
pub fn probe_tcp_status(host: &str, port: u16, timeout: Duration) -> (bool, String) {
    match connect_tcp_bounded(host, port, timeout) {
        Ok(stream) => {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            (true, "online".to_string())
        }
        Err(_) => (false, "offline".to_string()),
    }
}
