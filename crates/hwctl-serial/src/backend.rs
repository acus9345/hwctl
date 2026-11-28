//! `SerialPortBackend` implementing `hwctl_core::traits::SerialBackend`.

use std::io;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use hwctl_core::device::{DeviceKind, DeviceSummary};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::registry::{lookup_usb_device, lookup_usb_vendor};
use hwctl_core::safety::{
    format_payload_preview, validate_timeout_ms, ActionPreview, ApplyMode, SafetyCheck,
};
use hwctl_core::sensor::{parse_sensor_payload, ParseMode};
use hwctl_core::traits::{
    FlashRequest, FlashResult, FlashToolStatus, SerialBackend, SerialPortInfo, SerialQueryRequest,
    SerialQueryResult, SerialReadRequest, SerialReadResult, SerialResetMode, SerialResetRequest,
    SerialResetResult, SerialWriteRequest, SerialWriteResult,
};
use regex::Regex;
use serde_json::json;

use crate::flash::{build_flash_plan, execute_flash_plan, FlashEnvironment, SystemFlashEnvironment};
use crate::transport::{
    normalize_port_name, RawPortInfo, SerialStream, SerialTransport, SystemSerialTransport,
};

/// Default DTR/RTS pulse duration during `serial reset`.
const DEFAULT_RESET_PULSE: Duration = Duration::from_millis(50);
/// Per-read slice cap so blocking OS serial reads honor the overall deadline promptly.
const MAX_READ_SLICE: Duration = Duration::from_millis(50);
/// Chunk size for unbounded / `max_bytes`-only reads.
const CHUNK_READ_SIZE: usize = 1024;
/// Hard cap on unbounded `serial read` buffers when `max_bytes` is `None` (16 MiB).
const MAX_UNBOUNDED_READ_BYTES: usize = 16 * 1024 * 1024;
/// Sliding tail window scanned for `--until` regex to avoid O(N^2) rescans.
const REGEX_SCAN_TAIL_BYTES: usize = 16 * 1024;
/// Maximum wire bytes embedded in `preview.details["raw_hex"]`.
const MAX_PREVIEW_HEX_BYTES: usize = 256;
/// Default baud rate used when opening a port for `dtr-rts` reset.
const DEFAULT_RESET_BAUD: u32 = 115_200;
/// Standard bootloader-entry touch baud rate (Arduino Leonardo / RP2040 / SAMD).
const TOUCH_1200_BAUD: u32 = 1_200;

/// Production serial backend using `serialport`, `hwctl_core::registry`,
/// `hwctl_core::sensor`, `hwctl_core::safety`, and [`crate::flash`].
pub struct SerialPortBackend {
    transport: Arc<dyn SerialTransport>,
    flash_env: Arc<dyn FlashEnvironment>,
    reset_pulse: Duration,
}

impl Default for SerialPortBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SerialPortBackend {
    /// Construct a backend backed by the live host serial ports and flash tools.
    pub fn new() -> Self {
        Self {
            transport: Arc::new(SystemSerialTransport),
            flash_env: Arc::new(SystemFlashEnvironment),
            reset_pulse: DEFAULT_RESET_PULSE,
        }
    }

    /// Construct a backend with a custom [`SerialTransport`] (e.g. mock transport in tests).
    pub fn with_transport(transport: Arc<dyn SerialTransport>) -> Self {
        Self {
            transport,
            flash_env: Arc::new(SystemFlashEnvironment),
            reset_pulse: DEFAULT_RESET_PULSE,
        }
    }

    /// Construct a backend with custom [`SerialTransport`] and [`FlashEnvironment`].
    pub fn with_components(
        transport: Arc<dyn SerialTransport>,
        flash_env: Arc<dyn FlashEnvironment>,
    ) -> Self {
        Self {
            transport,
            flash_env,
            reset_pulse: DEFAULT_RESET_PULSE,
        }
    }

    /// Override the hold delay used during `serial reset` pulses (useful in unit tests).
    pub fn with_reset_pulse(mut self, pulse: Duration) -> Self {
        self.reset_pulse = pulse;
        self
    }

    /// Access the configured [`FlashEnvironment`] (e.g. for UF2 drive inspection).
    pub fn flash_environment(&self) -> &dyn FlashEnvironment {
        self.flash_env.as_ref()
    }
}

impl SerialBackend for SerialPortBackend {
    fn list_ports(&self) -> HwResult<Vec<SerialPortInfo>> {
        let mut ports: Vec<SerialPortInfo> = self
            .transport
            .available_ports()?
            .into_iter()
            .map(enrich_port_info)
            .collect();
        ports.sort_by(|a, b| a.port_name.cmp(&b.port_name));
        Ok(ports)
    }

    fn port_info(&self, port_name: &str) -> HwResult<SerialPortInfo> {
        let normalized = normalize_port_name(port_name);
        if normalized.is_empty() {
            return Err(HwError::invalid_input("serial port name cannot be empty"));
        }
        self.list_ports()?
            .into_iter()
            .find(|p| {
                p.port_name.eq_ignore_ascii_case(&normalized)
                    || p.id.eq_ignore_ascii_case(port_name.trim())
            })
            .ok_or_else(|| {
                HwError::not_found_with_hint(
                    format!("serial port '{port_name}' not found"),
                    "Run `hwctl serial list` to inspect available serial ports.",
                )
            })
    }

    fn read(&self, req: &SerialReadRequest) -> HwResult<SerialReadResult> {
        let port = validate_port_name(&req.port)?;
        validate_baud_rate(req.baud_rate)?;
        let timeout = validate_timeout_ms(req.timeout_ms)?;
        let until_re = compile_optional_regex(req.until_regex.as_deref())?;

        let slice_timeout = timeout.min(MAX_READ_SLICE);
        let mut stream = self.transport.open(&port, req.baud_rate, slice_timeout)?;
        let started = Instant::now();
        let deadline = started + timeout;

        read_bounded_from_stream(
            stream.as_mut(),
            &port,
            req.baud_rate,
            req.max_lines,
            req.max_bytes,
            until_re.as_ref(),
            req.parse_mode,
            started,
            deadline,
        )
    }

    fn write(&self, req: &SerialWriteRequest, mode: ApplyMode) -> HwResult<SerialWriteResult> {
        let port = validate_port_name(&req.port)?;
        validate_baud_rate(req.baud_rate)?;
        let timeout = validate_timeout_ms(req.timeout_ms)?;

        let wire_bytes = build_wire_payload(&req.payload, req.newline);
        let target_id = DeviceSummary::canonical_id(DeviceKind::Serial, &port);

        let raw_hex_preview = if wire_bytes.len() > MAX_PREVIEW_HEX_BYTES {
            format!(
                "{}... (+{} bytes)",
                hex::encode(&wire_bytes[..MAX_PREVIEW_HEX_BYTES]),
                wire_bytes.len() - MAX_PREVIEW_HEX_BYTES
            )
        } else {
            hex::encode(&wire_bytes)
        };

        let preview = ActionPreview::new(
            "serial.write",
            &target_id,
            format!(
                "Write {} bytes to {} at {} baud",
                wire_bytes.len(),
                port,
                req.baud_rate
            ),
        )
        .with_bytes_len(wire_bytes.len())
        .with_payload_preview(format_payload_preview(&wire_bytes, 128))
        .with_check(SafetyCheck::pass(
            "baud_rate_valid",
            format!("{} baud", req.baud_rate),
        ))
        .with_check(SafetyCheck::pass(
            "timeout_bounded",
            format!("{}ms", timeout.as_millis()),
        ))
        .with_detail("baud_rate", json!(req.baud_rate))
        .with_detail("newline", json!(req.newline))
        .with_detail("raw_hex", json!(raw_hex_preview));

        if mode.is_dry_run() {
            return Ok(SerialWriteResult {
                dry_run: true,
                port,
                bytes_written: 0,
                preview: Some(preview),
            });
        }

        let mut stream = self.transport.open(&port, req.baud_rate, timeout)?;
        stream.write_all(&wire_bytes)?;
        stream.flush()?;

        Ok(SerialWriteResult {
            dry_run: false,
            port,
            bytes_written: wire_bytes.len(),
            preview: None,
        })
    }

    fn query(&self, req: &SerialQueryRequest, mode: ApplyMode) -> HwResult<SerialQueryResult> {
        let port = validate_port_name(&req.port)?;
        validate_baud_rate(req.baud_rate)?;
        let timeout = validate_timeout_ms(req.timeout_ms)?;
        let until_re = compile_optional_regex(req.until_regex.as_deref())?;

        let wire_bytes = build_wire_payload(&req.send, req.newline);
        let target_id = DeviceSummary::canonical_id(DeviceKind::Serial, &port);

        let mut preview = ActionPreview::new(
            "serial.query",
            &target_id,
            format!(
                "Send {} bytes to {} at {} baud and read bounded response",
                wire_bytes.len(),
                port,
                req.baud_rate
            ),
        )
        .with_bytes_len(wire_bytes.len())
        .with_payload_preview(format_payload_preview(&wire_bytes, 128))
        .with_check(SafetyCheck::pass(
            "baud_rate_valid",
            format!("{} baud", req.baud_rate),
        ))
        .with_check(SafetyCheck::pass(
            "timeout_bounded",
            format!("{}ms", timeout.as_millis()),
        ))
        .with_detail("baud_rate", json!(req.baud_rate))
        .with_detail("newline", json!(req.newline))
        .with_detail("parse_mode", json!(req.parse_mode))
        .with_detail("timeout_ms", json!(req.timeout_ms));

        if let Some(ref pattern) = req.until_regex {
            preview = preview.with_detail("until_regex", json!(pattern));
        }
        if let Some(max_lines) = req.max_lines {
            preview = preview.with_detail("max_lines", json!(max_lines));
        }
        if let Some(max_bytes) = req.max_bytes {
            preview = preview.with_detail("max_bytes", json!(max_bytes));
        }

        if mode.is_dry_run() {
            return Ok(SerialQueryResult {
                dry_run: true,
                port,
                bytes_sent: 0,
                response: None,
                preview: Some(preview),
            });
        }

        // Open the port ONCE so write + read happen atomically without triggering
        // a second open/DTR auto-reset between transmit and receive.
        let started = Instant::now();
        let deadline = started + timeout;
        let mut stream = self.transport.open(&port, req.baud_rate, timeout)?;

        stream.write_all(&wire_bytes)?;
        stream.flush()?;

        let read_result = read_bounded_from_stream(
            stream.as_mut(),
            &port,
            req.baud_rate,
            req.max_lines,
            req.max_bytes,
            until_re.as_ref(),
            req.parse_mode,
            started,
            deadline,
        )?;

        Ok(SerialQueryResult {
            dry_run: false,
            port,
            bytes_sent: wire_bytes.len(),
            response: Some(read_result),
            preview: None,
        })
    }

    fn reset(&self, req: &SerialResetRequest, mode: ApplyMode) -> HwResult<SerialResetResult> {
        let port = validate_port_name(&req.port)?;
        let timeout = validate_timeout_ms(req.timeout_ms)?;
        let target_id = DeviceSummary::canonical_id(DeviceKind::Serial, &port);

        let (summary, sequence_desc) = match req.mode {
            SerialResetMode::DtrRts => (
                format!("Reset board on {port} via DTR/RTS pulse"),
                "open 115200 baud -> DTR=false, RTS=true -> hold -> RTS=false",
            ),
            SerialResetMode::Touch1200 => (
                format!("Trigger bootloader on {port} via 1200-baud touch"),
                "open 1200 baud -> DTR=false -> hold -> close",
            ),
        };

        let preview = ActionPreview::new("serial.reset", &target_id, summary)
            .with_check(SafetyCheck::pass(
                "timeout_bounded",
                format!("{}ms", timeout.as_millis()),
            ))
            .with_detail("mode", json!(req.mode))
            .with_detail("sequence", json!(sequence_desc));

        if mode.is_dry_run() {
            return Ok(SerialResetResult {
                dry_run: true,
                port,
                mode: req.mode,
                preview: Some(preview),
            });
        }

        let hold = self.reset_pulse.min(timeout);
        match req.mode {
            SerialResetMode::DtrRts => {
                let mut stream = self.transport.open(&port, DEFAULT_RESET_BAUD, timeout)?;
                stream.set_dtr(false)?;
                stream.set_rts(true)?;
                if !hold.is_zero() {
                    thread::sleep(hold);
                }
                stream.set_rts(false)?;
                stream.set_dtr(false)?;
            }
            SerialResetMode::Touch1200 => {
                let mut stream = self.transport.open(&port, TOUCH_1200_BAUD, timeout)?;
                stream.set_baud_rate(TOUCH_1200_BAUD)?;
                stream.set_dtr(false)?;
                if !hold.is_zero() {
                    thread::sleep(hold);
                }
                drop(stream);
            }
        }

        Ok(SerialResetResult {
            dry_run: false,
            port,
            mode: req.mode,
            preview: None,
        })
    }

    fn flash(&self, req: &FlashRequest, mode: ApplyMode) -> HwResult<FlashResult> {
        let timeout = validate_timeout_ms(req.timeout_ms)?;
        // Best-effort port listing so board heuristics work when target is a COM port,
        // without blocking UF2/offline flash planning if port enumeration fails.
        let known_ports = self.list_ports().unwrap_or_default();
        let (plan, checks) = build_flash_plan(req, &known_ports, self.flash_env.as_ref())?;

        if mode.is_dry_run() {
            let summary = if let Some(ref dest) = plan.uf2_destination {
                format!(
                    "Copy UF2 firmware {} ({} bytes) to {}",
                    plan.firmware_path.display(),
                    plan.firmware_size_bytes,
                    dest.display()
                )
            } else {
                format!(
                    "Flash {} ({} bytes) to {} using {}",
                    plan.firmware_path.display(),
                    plan.firmware_size_bytes,
                    plan.target,
                    plan.tool.as_str()
                )
            };

            let mut preview = ActionPreview::new("serial.flash", &plan.target, summary)
                .with_bytes_len(plan.firmware_size_bytes as usize)
                .with_command_argv(plan.command_argv.clone())
                .with_detail("board", json!(plan.board))
                .with_detail("tool", json!(plan.tool))
                .with_detail("firmware_sha256", json!(plan.firmware_sha256))
                .with_detail("firmware_size_bytes", json!(plan.firmware_size_bytes))
                .with_detail("timeout_ms", json!(req.timeout_ms));

            if let Some(ref dest) = plan.uf2_destination {
                preview = preview.with_detail("uf2_destination", json!(dest.to_string_lossy()));
            }
            if !plan.notes.is_empty() {
                preview = preview.with_detail("notes", json!(plan.notes));
            }
            for check in checks {
                preview = preview.with_check(check);
            }

            return Ok(FlashResult {
                dry_run: true,
                plan,
                executed: false,
                exit_code: None,
                stdout: None,
                stderr: None,
                elapsed_ms: None,
                preview: Some(preview),
            });
        }

        execute_flash_plan(&plan, timeout, self.flash_env.as_ref())
    }

    fn detect_flash_tools(&self) -> Vec<FlashToolStatus> {
        self.flash_env.detect_flash_tools()
    }
}

/// Convert a [`RawPortInfo`] into a [`SerialPortInfo`] enriched with USB registry
/// metadata and board-family / default flasher heuristics.
pub fn enrich_port_info(raw: RawPortInfo) -> SerialPortInfo {
    let known = match (raw.vid, raw.pid) {
        (Some(v), Some(p)) => lookup_usb_device(v, p),
        _ => None,
    };

    let manufacturer = raw
        .manufacturer
        .or_else(|| known.map(|k| k.vendor.to_string()))
        .or_else(|| raw.vid.and_then(lookup_usb_vendor).map(ToString::to_string));

    let product = raw
        .product
        .or_else(|| known.map(|k| k.product.to_string()));

    let (heuristic_board, heuristic_tool) = infer_board_heuristics(
        known,
        manufacturer.as_deref(),
        product.as_deref(),
    );

    SerialPortInfo {
        id: DeviceSummary::canonical_id(DeviceKind::Serial, &raw.port_name),
        port_name: raw.port_name,
        port_kind: raw.port_kind,
        vid: raw.vid,
        pid: raw.pid,
        serial_number: raw.serial_number,
        manufacturer,
        product,
        board_hint: heuristic_board,
        default_flash_tool: heuristic_tool,
    }
}

fn infer_board_heuristics(
    known: Option<&hwctl_core::registry::KnownUsbDevice>,
    manufacturer: Option<&str>,
    product: Option<&str>,
) -> (Option<String>, Option<String>) {
    let mut board = known.and_then(|k| k.board_family.map(ToString::to_string));
    let mut tool = known.and_then(|k| k.default_flash_tool.map(ToString::to_string));

    if board.is_some() && tool.is_some() {
        return (board, tool);
    }

    let haystack = format!(
        "{} {}",
        manufacturer.unwrap_or_default(),
        product.unwrap_or_default()
    )
    .to_ascii_lowercase();

    let (inferred_board, inferred_tool) =
        if haystack.contains("esp32") || haystack.contains("espressif") {
            (Some("esp32"), Some("esptool"))
        } else if haystack.contains("arduino") {
            (Some("arduino"), Some("avrdude"))
        } else if haystack.contains("rp2040")
            || haystack.contains("rp2350")
            || haystack.contains("raspberry pi pico")
            || haystack.contains("pico")
        {
            (Some("rp2040"), Some("picotool"))
        } else if haystack.contains("st-link") || haystack.contains("stlink") {
            (Some("stm32"), Some("probe-rs"))
        } else if haystack.contains("stm32") {
            (Some("stm32"), Some("stm32flash"))
        } else if haystack.contains("nrf52") || haystack.contains("nrf53") || haystack.contains("nordic") {
            (Some("nrf52"), Some("probe-rs"))
        } else {
            (None, None)
        };

    if board.is_none() {
        board = inferred_board.map(ToString::to_string);
    }
    if tool.is_none() {
        tool = inferred_tool.map(ToString::to_string);
    }

    (board, tool)
}

#[allow(clippy::too_many_arguments)]
fn read_bounded_from_stream(
    stream: &mut dyn SerialStream,
    port: &str,
    baud_rate: u32,
    max_lines: Option<usize>,
    max_bytes: Option<usize>,
    until_regex: Option<&Regex>,
    parse_mode: ParseMode,
    started: Instant,
    deadline: Instant,
) -> HwResult<SerialReadResult> {
    let mut buffer = Vec::new();
    let mut lines_seen: usize = 0;

    let stopped_reason = if max_bytes == Some(0) {
        "max_bytes".to_string()
    } else if max_lines == Some(0) {
        "max_lines".to_string()
    } else {
        let effective_max_bytes = max_bytes.unwrap_or(MAX_UNBOUNDED_READ_BYTES);
        let precise_stop = max_lines.is_some() || until_regex.is_some();
        let mut chunk = [0u8; CHUNK_READ_SIZE];

        loop {
            let now = Instant::now();
            if now >= deadline {
                break "timeout".to_string();
            }

            let remaining_cap = effective_max_bytes.saturating_sub(buffer.len());
            if remaining_cap == 0 {
                break if max_bytes.is_some() {
                    "max_bytes".to_string()
                } else {
                    "max_buffer_cap".to_string()
                };
            }

            let remaining_budget = deadline.saturating_duration_since(now);
            let slice_timeout = remaining_budget.min(MAX_READ_SLICE).max(Duration::from_millis(1));
            let _ = stream.set_timeout(slice_timeout);

            let want = if precise_stop {
                1
            } else {
                remaining_cap.min(CHUNK_READ_SIZE)
            };

            match stream.read(&mut chunk[..want]) {
                Ok(0) => break "eof".to_string(),
                Ok(n) => {
                    let received = &chunk[..n];
                    buffer.extend_from_slice(received);
                    lines_seen += received.iter().filter(|&&b| b == b'\n').count();

                    if let Some(re) = until_regex {
                        let start = buffer.len().saturating_sub(REGEX_SCAN_TAIL_BYTES);
                        let text = String::from_utf8_lossy(&buffer[start..]);
                        if re.is_match(&text) {
                            break "until_regex".to_string();
                        }
                    }

                    if let Some(limit) = max_lines {
                        if lines_seen >= limit {
                            break "max_lines".to_string();
                        }
                    }

                    if buffer.len() >= effective_max_bytes {
                        break if max_bytes.is_some() {
                            "max_bytes".to_string()
                        } else {
                            "max_buffer_cap".to_string()
                        };
                    }
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                    if Instant::now() >= deadline {
                        break "timeout".to_string();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(HwError::from(e)),
            }
        }
    };

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let raw_hex = hex::encode(&buffer);
    let raw_text = std::str::from_utf8(&buffer).ok().map(ToString::to_string);
    let parsed = parse_sensor_payload(&buffer, parse_mode)?;

    Ok(SerialReadResult {
        port: port.to_string(),
        baud_rate,
        bytes_read: buffer.len(),
        raw_hex,
        raw_text,
        parsed,
        stopped_reason,
        elapsed_ms,
    })
}

fn build_wire_payload(
    payload: &[u8],
    newline: hwctl_core::traits::NewlineMode,
) -> Vec<u8> {
    let suffix = newline.as_bytes();
    let mut out = Vec::with_capacity(payload.len() + suffix.len());
    out.extend_from_slice(payload);
    out.extend_from_slice(suffix);
    out
}

fn validate_port_name(raw: &str) -> HwResult<String> {
    let normalized = normalize_port_name(raw);
    if normalized.is_empty() {
        return Err(HwError::invalid_input("serial port name cannot be empty"));
    }
    Ok(normalized)
}

fn validate_baud_rate(baud_rate: u32) -> HwResult<()> {
    if baud_rate == 0 {
        return Err(HwError::invalid_input_with_hint(
            "baud_rate must be greater than 0",
            "Use a standard baud rate such as 9600, 115200, or 460800.",
        ));
    }
    Ok(())
}

fn compile_optional_regex(pattern: Option<&str>) -> HwResult<Option<Regex>> {
    match pattern {
        Some(pat) => Regex::new(pat).map(Some).map_err(|e| {
            HwError::invalid_input_with_hint(
                format!("invalid --until regex '{pat}': {e}"),
                "Provide a valid Rust regular expression.",
            )
        }),
        None => Ok(None),
    }
}
