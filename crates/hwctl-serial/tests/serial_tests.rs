//! Comprehensive unit and non-destructive tests for `hwctl-serial` (Slice S2).
//!
//! All mutating operations run exclusively against mocked serial transports,
//! mocked flash environments, and temporary directories — never against real hardware.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hwctl_core::envelope::HwError;
use hwctl_core::safety::{ApplyMode, MAX_TIMEOUT_MS};
use hwctl_core::sensor::ParseMode;
use hwctl_core::traits::{
    BoardFamily, FlashRequest, FlashToolKind, FlashToolStatus, NewlineMode, SerialBackend,
    SerialPortKind, SerialQueryRequest, SerialReadRequest, SerialResetMode, SerialResetRequest,
    SerialWriteRequest,
};
use hwctl_serial::{
    compute_file_sha256, detect_all_flash_tools, detect_uf2_drives_in, inspect_uf2_dir,
    normalize_port_name, run_process_bounded, CommandOutput, FlashEnvironment, RawPortInfo,
    SerialPortBackend, SerialStream, SerialTransport, Uf2DriveInfo,
};
use tempfile::TempDir;

// ============================================================================
// Mock Serial Transport & Stream
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum ControlEvent {
    Open { port: String, baud: u32 },
    SetBaud(u32),
    SetDtr(bool),
    SetRts(bool),
    Flush,
}

#[derive(Debug)]
enum ReadScriptItem {
    Bytes(Vec<u8>),
    Timeout,
}

#[derive(Default)]
struct MockTransportState {
    ports: Vec<RawPortInfo>,
    read_script: VecDeque<ReadScriptItem>,
    written: Vec<u8>,
    events: Vec<ControlEvent>,
    open_count: usize,
}

#[derive(Clone, Default)]
struct MockSerialTransport {
    state: Arc<Mutex<MockTransportState>>,
}

impl MockSerialTransport {
    fn with_ports(ports: Vec<RawPortInfo>) -> Self {
        let transport = Self::default();
        transport.state.lock().unwrap().ports = ports;
        transport
    }

    fn push_read_bytes(&self, bytes: impl AsRef<[u8]>) {
        self.state
            .lock()
            .unwrap()
            .read_script
            .push_back(ReadScriptItem::Bytes(bytes.as_ref().to_vec()));
    }

    fn push_read_timeout(&self) {
        self.state
            .lock()
            .unwrap()
            .read_script
            .push_back(ReadScriptItem::Timeout);
    }

    fn open_count(&self) -> usize {
        self.state.lock().unwrap().open_count
    }

    fn written_bytes(&self) -> Vec<u8> {
        self.state.lock().unwrap().written.clone()
    }

    fn events(&self) -> Vec<ControlEvent> {
        self.state.lock().unwrap().events.clone()
    }
}

struct MockSerialStream {
    state: Arc<Mutex<MockTransportState>>,
}

impl SerialStream for MockSerialStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut st = self.state.lock().unwrap();
        let Some(front) = st.read_script.front_mut() else {
            return Ok(0);
        };
        match front {
            ReadScriptItem::Timeout => {
                // Keep timing out once we reach a Timeout marker so deadline tests
                // reliably expire unless followed by more scripted items.
                if st.read_script.len() > 1 {
                    st.read_script.pop_front();
                } else {
                    // Brief sleep to avoid spinning CPU during timeout tests.
                    drop(st);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(io::Error::new(io::ErrorKind::TimedOut, "mock serial timeout"))
            }
            ReadScriptItem::Bytes(data) => {
                let n = buf.len().min(data.len());
                buf[..n].copy_from_slice(&data[..n]);
                data.drain(..n);
                if data.is_empty() {
                    st.read_script.pop_front();
                }
                Ok(n)
            }
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.state.lock().unwrap().written.extend_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.state.lock().unwrap().events.push(ControlEvent::Flush);
        Ok(())
    }

    fn set_timeout(&mut self, _timeout: Duration) -> hwctl_core::HwResult<()> {
        Ok(())
    }

    fn set_baud_rate(&mut self, baud_rate: u32) -> hwctl_core::HwResult<()> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(ControlEvent::SetBaud(baud_rate));
        Ok(())
    }

    fn set_dtr(&mut self, level: bool) -> hwctl_core::HwResult<()> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(ControlEvent::SetDtr(level));
        Ok(())
    }

    fn set_rts(&mut self, level: bool) -> hwctl_core::HwResult<()> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(ControlEvent::SetRts(level));
        Ok(())
    }
}

impl SerialTransport for MockSerialTransport {
    fn available_ports(&self) -> hwctl_core::HwResult<Vec<RawPortInfo>> {
        Ok(self.state.lock().unwrap().ports.clone())
    }

    fn open(
        &self,
        port_name: &str,
        baud_rate: u32,
        _timeout: Duration,
    ) -> hwctl_core::HwResult<Box<dyn SerialStream>> {
        let mut st = self.state.lock().unwrap();
        st.open_count += 1;
        st.events.push(ControlEvent::Open {
            port: port_name.to_string(),
            baud: baud_rate,
        });
        Ok(Box::new(MockSerialStream {
            state: Arc::clone(&self.state),
        }))
    }
}

// ============================================================================
// Mock Flash Environment
// ============================================================================

#[derive(Default)]
struct MockFlashEnvState {
    installed_tools: BTreeMap<String, String>,
    uf2_drives: Vec<Uf2DriveInfo>,
    executed_commands: Vec<Vec<String>>,
    next_output: Option<Result<CommandOutput, String>>,
    fail_with_timeout: bool,
}

#[derive(Clone, Default)]
struct MockFlashEnvironment {
    state: Arc<Mutex<MockFlashEnvState>>,
}

impl MockFlashEnvironment {
    fn install_tool(&self, tool: FlashToolKind, path: &str) {
        self.state
            .lock()
            .unwrap()
            .installed_tools
            .insert(tool.as_str().to_string(), path.to_string());
    }

    fn set_uf2_drives(&self, drives: Vec<Uf2DriveInfo>) {
        self.state.lock().unwrap().uf2_drives = drives;
    }

    fn set_command_output(&self, output: CommandOutput) {
        self.state.lock().unwrap().next_output = Some(Ok(output));
    }

    fn set_timeout_error(&self) {
        self.state.lock().unwrap().fail_with_timeout = true;
    }

    fn executed_commands(&self) -> Vec<Vec<String>> {
        self.state.lock().unwrap().executed_commands.clone()
    }
}

impl FlashEnvironment for MockFlashEnvironment {
    fn detect_flash_tools(&self) -> Vec<FlashToolStatus> {
        let st = self.state.lock().unwrap();
        let all = [
            FlashToolKind::Esptool,
            FlashToolKind::Avrdude,
            FlashToolKind::ProbeRs,
            FlashToolKind::ArduinoCli,
            FlashToolKind::DfuUtil,
            FlashToolKind::Stm32flash,
            FlashToolKind::Bossac,
            FlashToolKind::Picotool,
        ];
        let mut out: Vec<FlashToolStatus> = all
            .into_iter()
            .map(|kind| {
                let path = st.installed_tools.get(kind.as_str()).cloned();
                FlashToolStatus {
                    tool: kind,
                    binary: kind.as_str().to_string(),
                    available: path.is_some(),
                    path,
                    version: None,
                }
            })
            .collect();
        out.push(FlashToolStatus {
            tool: FlashToolKind::Uf2,
            binary: "built-in (UF2)".to_string(),
            available: true,
            path: None,
            version: Some("built-in".to_string()),
        });
        out
    }

    fn detect_uf2_drives(&self) -> Vec<Uf2DriveInfo> {
        self.state.lock().unwrap().uf2_drives.clone()
    }

    fn run_command(
        &self,
        argv: &[String],
        timeout: Duration,
    ) -> hwctl_core::HwResult<CommandOutput> {
        let mut st = self.state.lock().unwrap();
        st.executed_commands.push(argv.to_vec());
        if st.fail_with_timeout {
            return Err(HwError::timeout("mock flasher", timeout.as_millis() as u64));
        }
        match st.next_output.take() {
            Some(Ok(out)) => Ok(out),
            Some(Err(msg)) => Err(HwError::backend("serial", msg)),
            None => Ok(CommandOutput {
                exit_code: 0,
                stdout: "Flashed OK".to_string(),
                stderr: String::new(),
                elapsed_ms: 42,
            }),
        }
    }
}

fn sample_ports() -> Vec<RawPortInfo> {
    vec![
        RawPortInfo {
            port_name: "COM9".to_string(),
            port_kind: SerialPortKind::Usb,
            vid: Some(0x2341),
            pid: Some(0x0043),
            serial_number: Some("UNO-001".to_string()),
            manufacturer: None,
            product: None,
        },
        RawPortInfo {
            port_name: "COM3".to_string(),
            port_kind: SerialPortKind::Usb,
            vid: Some(0x303A),
            pid: Some(0x1001),
            serial_number: Some("ESP-42".to_string()),
            manufacturer: None,
            product: None,
        },
        RawPortInfo {
            port_name: "COM5".to_string(),
            port_kind: SerialPortKind::Usb,
            vid: Some(0x1234),
            pid: Some(0x5678),
            serial_number: None,
            manufacturer: Some("Acme Robotics".to_string()),
            product: Some("Custom RP2040 Sensor Node".to_string()),
        },
    ]
}

// ============================================================================
// Port Discovery & Board Heuristics Tests
// ============================================================================

#[test]
fn list_ports_enriches_registry_and_heuristics_and_sorts() {
    let transport = Arc::new(MockSerialTransport::with_ports(sample_ports()));
    let backend = SerialPortBackend::with_transport(transport);

    let ports = backend.list_ports().unwrap();
    assert_eq!(ports.len(), 3);
    assert_eq!(ports[0].port_name, "COM3");
    assert_eq!(ports[1].port_name, "COM5");
    assert_eq!(ports[2].port_name, "COM9");

    // ESP32 matched via hwctl_core::registry
    assert_eq!(ports[0].id, "serial:COM3");
    assert_eq!(ports[0].manufacturer.as_deref(), Some("Espressif Systems"));
    assert_eq!(ports[0].board_hint.as_deref(), Some("esp32"));
    assert_eq!(ports[0].default_flash_tool.as_deref(), Some("esptool"));

    // Custom VID:PID matched via product string heuristics
    assert_eq!(ports[1].id, "serial:COM5");
    assert_eq!(ports[1].board_hint.as_deref(), Some("rp2040"));
    assert_eq!(ports[1].default_flash_tool.as_deref(), Some("picotool"));

    // Arduino Uno matched via registry
    assert_eq!(ports[2].id, "serial:COM9");
    assert_eq!(ports[2].manufacturer.as_deref(), Some("Arduino SA"));
    assert_eq!(ports[2].board_hint.as_deref(), Some("arduino"));
    assert_eq!(ports[2].default_flash_tool.as_deref(), Some("avrdude"));

    // Lookup by raw name and canonical ID
    assert_eq!(backend.port_info("com3").unwrap().id, "serial:COM3");
    assert_eq!(backend.port_info("serial:COM9").unwrap().port_name, "COM9");
    assert!(matches!(
        backend.port_info("COM99"),
        Err(HwError::NotFound { .. })
    ));
}

#[test]
fn normalize_port_name_strips_canonical_prefix() {
    assert_eq!(normalize_port_name("serial:COM3"), "COM3");
    assert_eq!(normalize_port_name("SERIAL: /dev/ttyUSB0 "), "/dev/ttyUSB0");
    assert_eq!(normalize_port_name("COM10"), "COM10");
}

// ============================================================================
// Bounded Read & Sensor Parsing Tests
// ============================================================================

#[test]
fn read_max_lines_stops_at_exact_line_boundary_and_parses_kv() {
    let transport = Arc::new(MockSerialTransport::default());
    transport.push_read_bytes(b"temp=23.5 hum=60.1\ntemp=24.0 hum=59.8\ntemp=99.9 hum=10.0\n");
    let backend = SerialPortBackend::with_transport(transport);

    let res = backend
        .read(&SerialReadRequest {
            port: "serial:COM3".to_string(),
            baud_rate: 115_200,
            max_lines: Some(2),
            max_bytes: None,
            until_regex: None,
            parse_mode: ParseMode::Auto,
            timeout_ms: 1_000,
        })
        .unwrap();

    assert_eq!(res.port, "COM3");
    assert_eq!(res.stopped_reason, "max_lines");
    assert_eq!(res.parsed.detected_mode, ParseMode::Kv);
    assert_eq!(res.parsed.readings.len(), 2);
    assert_eq!(res.parsed.readings[0].fields["temp"], serde_json::json!(23.5));
    assert_eq!(res.parsed.readings[1].fields["hum"], serde_json::json!(59.8));
}

#[test]
fn read_max_bytes_caps_payload_and_parses_hex_for_binary() {
    let transport = Arc::new(MockSerialTransport::default());
    transport.push_read_bytes([0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02]);
    let backend = SerialPortBackend::with_transport(transport);

    let res = backend
        .read(&SerialReadRequest {
            port: "COM3".to_string(),
            baud_rate: 115_200,
            max_lines: None,
            max_bytes: Some(4),
            until_regex: None,
            parse_mode: ParseMode::Auto,
            timeout_ms: 1_000,
        })
        .unwrap();

    assert_eq!(res.stopped_reason, "max_bytes");
    assert_eq!(res.bytes_read, 4);
    assert_eq!(res.raw_hex, "deadbeef");
    assert!(res.raw_text.is_none());
    assert_eq!(res.parsed.detected_mode, ParseMode::Hex);
}

#[test]
fn read_until_regex_stops_immediately_on_match_and_parses_json() {
    let transport = Arc::new(MockSerialTransport::default());
    transport.push_read_bytes(b"{\"temp\":22.4,\"status\":\"READY\"}\nIGNORED_TRAILING\n");
    let backend = SerialPortBackend::with_transport(transport);

    let res = backend
        .read(&SerialReadRequest {
            port: "COM3".to_string(),
            baud_rate: 115_200,
            max_lines: None,
            max_bytes: None,
            until_regex: Some(r"READY.*?\n".to_string()),
            parse_mode: ParseMode::Json,
            timeout_ms: 1_000,
        })
        .unwrap();

    assert_eq!(res.stopped_reason, "until_regex");
    assert_eq!(res.parsed.detected_mode, ParseMode::Json);
    assert_eq!(res.parsed.readings.len(), 1);
    assert_eq!(res.parsed.readings[0].fields["temp"], serde_json::json!(22.4));
    assert!(!res.raw_text.unwrap().contains("IGNORED_TRAILING"));
}

#[test]
fn read_timeout_returns_partial_data_with_timeout_reason() {
    let transport = Arc::new(MockSerialTransport::default());
    transport.push_read_bytes(b"temp,hum\n21.5,55\n");
    transport.push_read_timeout();
    let backend = SerialPortBackend::with_transport(transport);

    let res = backend
        .read(&SerialReadRequest {
            port: "COM3".to_string(),
            baud_rate: 115_200,
            max_lines: Some(10),
            max_bytes: None,
            until_regex: None,
            parse_mode: ParseMode::Csv,
            timeout_ms: 60,
        })
        .unwrap();

    assert_eq!(res.stopped_reason, "timeout");
    assert_eq!(res.parsed.detected_mode, ParseMode::Csv);
    assert_eq!(res.parsed.readings.len(), 1);
    assert_eq!(res.parsed.readings[0].fields["temp"], serde_json::json!(21.5));
}

#[test]
fn read_validates_inputs_before_opening_port() {
    let transport = Arc::new(MockSerialTransport::default());
    let backend = SerialPortBackend::with_transport(transport.clone());

    let bad_regex = backend.read(&SerialReadRequest {
        port: "COM3".to_string(),
        baud_rate: 115_200,
        max_lines: None,
        max_bytes: None,
        until_regex: Some("[unclosed".to_string()),
        parse_mode: ParseMode::Auto,
        timeout_ms: 1_000,
    });
    assert!(matches!(bad_regex, Err(HwError::InvalidInput { .. })));

    let zero_baud = backend.read(&SerialReadRequest {
        port: "COM3".to_string(),
        baud_rate: 0,
        max_lines: None,
        max_bytes: None,
        until_regex: None,
        parse_mode: ParseMode::Auto,
        timeout_ms: 1_000,
    });
    assert!(matches!(zero_baud, Err(HwError::InvalidInput { .. })));

    let huge_timeout = backend.read(&SerialReadRequest {
        port: "COM3".to_string(),
        baud_rate: 115_200,
        max_lines: None,
        max_bytes: None,
        until_regex: None,
        parse_mode: ParseMode::Auto,
        timeout_ms: MAX_TIMEOUT_MS + 1,
    });
    assert!(matches!(huge_timeout, Err(HwError::InvalidInput { .. })));

    assert_eq!(transport.open_count(), 0);
}

// ============================================================================
// Gated Write, Atomic Query & Reset Tests
// ============================================================================

#[test]
fn write_dry_run_never_opens_port_and_apply_writes_with_newline() {
    let transport = Arc::new(MockSerialTransport::default());
    let backend = SerialPortBackend::with_transport(transport.clone());

    let req = SerialWriteRequest {
        port: "serial:COM3".to_string(),
        baud_rate: 115_200,
        payload: b"AT+GMR".to_vec(),
        newline: NewlineMode::Crlf,
        timeout_ms: 1_000,
    };

    let preview_res = backend.write(&req, ApplyMode::DryRun).unwrap();
    assert!(preview_res.dry_run);
    assert_eq!(preview_res.bytes_written, 0);
    assert_eq!(transport.open_count(), 0);
    let preview = preview_res.preview.expect("dry-run must return preview");
    assert_eq!(preview.action, "serial.write");
    assert_eq!(preview.target, "serial:COM3");
    assert_eq!(preview.bytes_len, Some(8));
    assert!(preview.payload_preview.unwrap().contains("AT+GMR"));

    let apply_res = backend.write(&req, ApplyMode::Apply).unwrap();
    assert!(!apply_res.dry_run);
    assert_eq!(apply_res.bytes_written, 8);
    assert!(apply_res.preview.is_none());
    assert_eq!(transport.open_count(), 1);
    assert_eq!(transport.written_bytes(), b"AT+GMR\r\n");
}

#[test]
fn query_dry_run_and_atomic_single_open_apply() {
    let transport = Arc::new(MockSerialTransport::default());
    transport.push_read_bytes(b"temp=25.1 hum=48.0\r\nOK\r\n");
    let backend = SerialPortBackend::with_transport(transport.clone());

    let req = SerialQueryRequest {
        port: "COM3".to_string(),
        baud_rate: 115_200,
        send: b"READ".to_vec(),
        newline: NewlineMode::Lf,
        until_regex: Some("OK\r?\n".to_string()),
        max_lines: None,
        max_bytes: None,
        parse_mode: ParseMode::Lines,
        timeout_ms: 1_000,
    };

    let dry = backend.query(&req, ApplyMode::DryRun).unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.bytes_sent, 0);
    assert!(dry.response.is_none());
    assert!(dry.preview.is_some());
    assert_eq!(transport.open_count(), 0);

    let applied = backend.query(&req, ApplyMode::Apply).unwrap();
    assert!(!applied.dry_run);
    assert_eq!(applied.bytes_sent, 5);
    assert_eq!(transport.open_count(), 1, "query must open the port atomically once");
    assert_eq!(transport.written_bytes(), b"READ\n");

    let resp = applied.response.expect("apply query must return response");
    assert_eq!(resp.stopped_reason, "until_regex");
    assert_eq!(resp.parsed.readings.len(), 2);
}

#[test]
fn reset_dry_run_and_dtr_rts_and_1200_touch_sequences() {
    let transport = Arc::new(MockSerialTransport::default());
    let backend = SerialPortBackend::with_transport(transport.clone())
        .with_reset_pulse(Duration::ZERO);

    let dtr_req = SerialResetRequest {
        port: "COM3".to_string(),
        mode: SerialResetMode::DtrRts,
        timeout_ms: 1_000,
    };
    let dry = backend.reset(&dtr_req, ApplyMode::DryRun).unwrap();
    assert!(dry.dry_run);
    assert!(dry.preview.is_some());
    assert_eq!(transport.open_count(), 0);

    let res = backend.reset(&dtr_req, ApplyMode::Apply).unwrap();
    assert!(!res.dry_run);
    assert_eq!(res.mode, SerialResetMode::DtrRts);
    let events = transport.events();
    assert!(events.contains(&ControlEvent::Open {
        port: "COM3".to_string(),
        baud: 115_200,
    }));
    assert!(events.contains(&ControlEvent::SetRts(true)));
    assert!(events.contains(&ControlEvent::SetRts(false)));

    let transport2 = Arc::new(MockSerialTransport::default());
    let backend2 = SerialPortBackend::with_transport(transport2.clone())
        .with_reset_pulse(Duration::ZERO);
    let touch_req = SerialResetRequest {
        port: "COM4".to_string(),
        mode: SerialResetMode::Touch1200,
        timeout_ms: 1_000,
    };
    let res2 = backend2.reset(&touch_req, ApplyMode::Apply).unwrap();
    assert!(!res2.dry_run);
    assert_eq!(res2.mode, SerialResetMode::Touch1200);
    let events2 = transport2.events();
    assert!(events2.contains(&ControlEvent::Open {
        port: "COM4".to_string(),
        baud: 1_200,
    }));
    assert!(events2.contains(&ControlEvent::SetBaud(1_200)));
    assert!(events2.contains(&ControlEvent::SetDtr(false)));
}

// ============================================================================
// Flash Tool Planning, Execution & Temp-Dir UF2 Flashing Tests
// ============================================================================

#[test]
fn flash_plan_infers_esptool_from_port_and_computes_sha256() {
    let tmp = TempDir::new().unwrap();
    let fw_path = tmp.path().join("app.bin");
    let fw_bytes = b"ESP32_FIRMWARE_IMAGE_PAYLOAD";
    fs::write(&fw_path, fw_bytes).unwrap();
    let (expected_size, expected_sha) = compute_file_sha256(&fw_path).unwrap();
    assert_eq!(expected_size, fw_bytes.len() as u64);
    assert_eq!(expected_sha.len(), 64);

    let transport = Arc::new(MockSerialTransport::with_ports(sample_ports()));
    let flash_env = Arc::new(MockFlashEnvironment::default());
    flash_env.install_tool(FlashToolKind::Esptool, "/usr/bin/esptool");

    let backend = SerialPortBackend::with_components(transport, flash_env.clone());

    let req = FlashRequest {
        target: "serial:COM3".to_string(),
        firmware_path: fw_path.clone(),
        board: BoardFamily::Auto,
        tool: FlashToolKind::Auto,
        baud_rate: Some(921_600),
        fqbn: None,
        chip: Some("esp32s3".to_string()),
        timeout_ms: 30_000,
    };

    let dry = backend.flash(&req, ApplyMode::DryRun).unwrap();
    assert!(dry.dry_run);
    assert!(!dry.executed);
    assert_eq!(dry.plan.board, BoardFamily::Esp32);
    assert_eq!(dry.plan.tool, FlashToolKind::Esptool);
    assert_eq!(dry.plan.firmware_size_bytes, expected_size);
    assert_eq!(dry.plan.firmware_sha256, expected_sha);
    assert_eq!(dry.plan.command_argv[0], "/usr/bin/esptool");
    assert!(dry.plan.command_argv.contains(&"esp32s3".to_string()));
    assert!(dry.plan.command_argv.contains(&"COM3".to_string()));
    assert!(dry.plan.command_argv.contains(&"921600".to_string()));
    assert!(flash_env.executed_commands().is_empty());

    let applied = backend.flash(&req, ApplyMode::Apply).unwrap();
    assert!(!applied.dry_run);
    assert!(applied.executed);
    assert_eq!(applied.exit_code, Some(0));
    assert_eq!(flash_env.executed_commands().len(), 1);
    assert_eq!(flash_env.executed_commands()[0], dry.plan.command_argv);
}

#[test]
fn flash_plan_covers_external_tools_and_missing_tool_apply_fails() {
    let tmp = TempDir::new().unwrap();
    let hex_fw = tmp.path().join("blink.hex");
    fs::write(&hex_fw, b":00000001FF\n").unwrap();

    let transport = Arc::new(MockSerialTransport::with_ports(sample_ports()));
    let flash_env = Arc::new(MockFlashEnvironment::default());
    let backend = SerialPortBackend::with_components(transport, flash_env.clone());

    // Dry-run succeeds even when avrdude is NOT installed on PATH, flagging safety check.
    let avrdude_req = FlashRequest {
        target: "COM9".to_string(),
        firmware_path: hex_fw.clone(),
        board: BoardFamily::Auto,
        tool: FlashToolKind::Auto,
        baud_rate: None,
        fqbn: None,
        chip: None,
        timeout_ms: 10_000,
    };
    let dry = backend.flash(&avrdude_req, ApplyMode::DryRun).unwrap();
    assert_eq!(dry.plan.tool, FlashToolKind::Avrdude);
    assert_eq!(dry.plan.command_argv[0], "avrdude");
    let preview = dry.preview.unwrap();
    assert!(preview
        .safety_checks
        .iter()
        .any(|c| c.name == "flash_tool_available" && !c.passed));

    // Apply fails cleanly with NotFound when tool is missing.
    let apply_missing = backend.flash(&avrdude_req, ApplyMode::Apply);
    assert!(matches!(apply_missing, Err(HwError::NotFound { .. })));

    // arduino-cli requires --fqbn; probe-rs requires --chip.
    let arduino_no_fqbn = backend.flash(
        &FlashRequest {
            target: "COM9".to_string(),
            firmware_path: hex_fw.clone(),
            board: BoardFamily::Arduino,
            tool: FlashToolKind::ArduinoCli,
            baud_rate: None,
            fqbn: None,
            chip: None,
            timeout_ms: 10_000,
        },
        ApplyMode::DryRun,
    );
    assert!(matches!(arduino_no_fqbn, Err(HwError::InvalidInput { .. })));

    let arduino_ok = backend
        .flash(
            &FlashRequest {
                target: "COM9".to_string(),
                firmware_path: hex_fw.clone(),
                board: BoardFamily::Arduino,
                tool: FlashToolKind::ArduinoCli,
                baud_rate: None,
                fqbn: Some("arduino:avr:uno".to_string()),
                chip: None,
                timeout_ms: 10_000,
            },
            ApplyMode::DryRun,
        )
        .unwrap();
    assert!(arduino_ok.plan.command_argv.contains(&"arduino:avr:uno".to_string()));

    let probe_ok = backend
        .flash(
            &FlashRequest {
                target: "0483:374b".to_string(),
                firmware_path: hex_fw.clone(),
                board: BoardFamily::Stm32,
                tool: FlashToolKind::ProbeRs,
                baud_rate: None,
                fqbn: None,
                chip: Some("STM32F401RETx".to_string()),
                timeout_ms: 10_000,
            },
            ApplyMode::DryRun,
        )
        .unwrap();
    assert!(probe_ok.plan.command_argv.contains(&"--probe".to_string()));
    assert!(probe_ok.plan.command_argv.contains(&"STM32F401RETx".to_string()));

    let bin_fw = tmp.path().join("fw.bin");
    fs::write(&bin_fw, b"BINPAYLOAD").unwrap();

    let dfu_ok = backend
        .flash(
            &FlashRequest {
                target: "auto".to_string(),
                firmware_path: bin_fw.clone(),
                board: BoardFamily::Stm32,
                tool: FlashToolKind::DfuUtil,
                baud_rate: None,
                fqbn: None,
                chip: None,
                timeout_ms: 10_000,
            },
            ApplyMode::DryRun,
        )
        .unwrap();
    assert!(dfu_ok.plan.command_argv.contains(&"0x08000000:leave".to_string()));

    let stm32_ok = backend
        .flash(
            &FlashRequest {
                target: "COM6".to_string(),
                firmware_path: bin_fw.clone(),
                board: BoardFamily::Stm32,
                tool: FlashToolKind::Stm32flash,
                baud_rate: Some(57_600),
                fqbn: None,
                chip: None,
                timeout_ms: 10_000,
            },
            ApplyMode::DryRun,
        )
        .unwrap();
    assert!(stm32_ok.plan.command_argv.contains(&"57600".to_string()));
    assert!(stm32_ok.plan.command_argv.contains(&"COM6".to_string()));

    let bossac_ok = backend
        .flash(
            &FlashRequest {
                target: "COM7".to_string(),
                firmware_path: bin_fw.clone(),
                board: BoardFamily::Arduino,
                tool: FlashToolKind::Bossac,
                baud_rate: None,
                fqbn: None,
                chip: None,
                timeout_ms: 10_000,
            },
            ApplyMode::DryRun,
        )
        .unwrap();
    assert!(bossac_ok.plan.command_argv.contains(&"--port=COM7".to_string()));

    let picotool_ok = backend
        .flash(
            &FlashRequest {
                target: "auto".to_string(),
                firmware_path: bin_fw,
                board: BoardFamily::Rp2040,
                tool: FlashToolKind::Picotool,
                baud_rate: None,
                fqbn: None,
                chip: None,
                timeout_ms: 10_000,
            },
            ApplyMode::DryRun,
        )
        .unwrap();
    assert_eq!(picotool_ok.plan.command_argv[0], "picotool");
    assert!(picotool_ok.plan.command_argv.contains(&"load".to_string()));

    // Non-zero exit code from external flasher propagates as Backend error.
    flash_env.install_tool(FlashToolKind::Avrdude, "/usr/bin/avrdude");
    flash_env.set_command_output(CommandOutput {
        exit_code: 1,
        stdout: String::new(),
        stderr: "avrdude: stk500_getsync(): not in sync".to_string(),
        elapsed_ms: 15,
    });
    let failed = backend.flash(&avrdude_req, ApplyMode::Apply);
    assert!(matches!(failed, Err(HwError::Backend { .. })));

    // Timeout error propagates as HwError::Timeout.
    flash_env.set_timeout_error();
    let timed_out = backend.flash(&avrdude_req, ApplyMode::Apply);
    assert!(matches!(timed_out, Err(HwError::Timeout { .. })));
}

#[test]
fn uf2_detection_dry_run_and_atomic_apply_in_temp_dir() {
    let tmp = TempDir::new().unwrap();
    let uf2_drive = tmp.path().join("RPI-RP2");
    let non_uf2_dir = tmp.path().join("NOT-UF2");
    fs::create_dir_all(&uf2_drive).unwrap();
    fs::create_dir_all(&non_uf2_dir).unwrap();

    fs::write(
        uf2_drive.join("INFO_UF2.TXT"),
        "UF2 Bootloader v3.0\r\nModel: Raspberry Pi RP2\r\nBoard-ID: RPI-RP2\r\n",
    )
    .unwrap();

    let fw_path = tmp.path().join("blink.uf2");
    let fw_bytes = b"UF2\n\x57\x51\x5d\x9eSIMULATED_UF2_BLOCK_DATA_1234567890";
    fs::write(&fw_path, fw_bytes).unwrap();
    let (expected_size, expected_sha) = compute_file_sha256(&fw_path).unwrap();

    // Direct inspection & scan of candidate directories
    let drives = detect_uf2_drives_in(&[uf2_drive.clone(), non_uf2_dir.clone()]);
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0].model.as_deref(), Some("Raspberry Pi RP2"));
    assert_eq!(drives[0].board_id.as_deref(), Some("RPI-RP2"));
    assert!(inspect_uf2_dir(&non_uf2_dir).is_none());

    let transport = Arc::new(MockSerialTransport::default());
    let flash_env = Arc::new(MockFlashEnvironment::default());
    flash_env.set_uf2_drives(drives);
    let backend = SerialPortBackend::with_components(transport, flash_env.clone());

    // Guardrail: refuse to flash UF2 into a directory missing INFO_UF2.TXT.
    let blocked = backend.flash(
        &FlashRequest {
            target: non_uf2_dir.to_string_lossy().to_string(),
            firmware_path: fw_path.clone(),
            board: BoardFamily::Auto,
            tool: FlashToolKind::Uf2,
            baud_rate: None,
            fqbn: None,
            chip: None,
            timeout_ms: 10_000,
        },
        ApplyMode::DryRun,
    );
    assert!(matches!(blocked, Err(HwError::DeviceBlocked { .. })));

    // Auto-detect UF2 drive in dry-run: must NOT write destination file yet.
    let req = FlashRequest {
        target: "auto".to_string(),
        firmware_path: fw_path.clone(),
        board: BoardFamily::Auto,
        tool: FlashToolKind::Auto,
        baud_rate: None,
        fqbn: None,
        chip: None,
        timeout_ms: 10_000,
    };
    let dry = backend.flash(&req, ApplyMode::DryRun).unwrap();
    assert!(dry.dry_run);
    assert!(!dry.executed);
    assert_eq!(dry.plan.tool, FlashToolKind::Uf2);
    assert_eq!(dry.plan.firmware_size_bytes, expected_size);
    assert_eq!(dry.plan.firmware_sha256, expected_sha);
    let dest = dry.plan.uf2_destination.clone().expect("uf2 destination set");
    assert_eq!(dest, uf2_drive.join("blink.uf2"));
    assert!(!dest.exists(), "dry-run must not copy firmware");

    // Apply performs atomic copy into the verified UF2 temp dir.
    let applied = backend.flash(&req, ApplyMode::Apply).unwrap();
    assert!(!applied.dry_run);
    assert!(applied.executed);
    assert_eq!(applied.exit_code, Some(0));
    assert!(dest.is_file());
    assert_eq!(fs::read(&dest).unwrap(), fw_bytes);

    // Ensure no stray temp staging files remain in the UF2 directory.
    let entries: Vec<String> = fs::read_dir(&uf2_drive)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(!entries.iter().any(|name| name.starts_with(".hwctl-uf2-")));

    // Ambiguous when 2 UF2 drives exist and target is "auto".
    let uf2_drive_2 = tmp.path().join("PICO-2");
    fs::create_dir_all(&uf2_drive_2).unwrap();
    fs::write(uf2_drive_2.join("INFO_UF2.TXT"), "Model: Pico 2\n").unwrap();
    flash_env.set_uf2_drives(detect_uf2_drives_in(&[
        uf2_drive.clone(),
        uf2_drive_2.clone(),
    ]));
    let ambiguous = backend.flash(&req, ApplyMode::DryRun);
    assert!(matches!(ambiguous, Err(HwError::AmbiguousDevice { .. })));

    // Explicit path with uf2: prefix resolves cleanly even with multiple drives.
    let explicit_req = FlashRequest {
        target: format!("uf2:{}", uf2_drive_2.display()),
        firmware_path: fw_path,
        board: BoardFamily::Auto,
        tool: FlashToolKind::Auto,
        baud_rate: None,
        fqbn: None,
        chip: None,
        timeout_ms: 10_000,
    };
    let explicit_applied = backend.flash(&explicit_req, ApplyMode::Apply).unwrap();
    assert!(explicit_applied.executed);
    assert_eq!(fs::read(uf2_drive_2.join("blink.uf2")).unwrap(), fw_bytes);
}

#[test]
fn run_process_bounded_handles_invalid_and_missing_binaries() {
    assert!(matches!(
        run_process_bounded(&[], Duration::from_secs(1)),
        Err(HwError::InvalidInput { .. })
    ));
    let missing = vec!["hwctl_nonexistent_flasher_binary_xyz_999".to_string()];
    assert!(matches!(
        run_process_bounded(&missing, Duration::from_secs(1)),
        Err(HwError::NotFound { .. })
    ));
}

#[test]
fn flash_rejects_missing_or_directory_firmware() {
    let tmp = TempDir::new().unwrap();
    let backend = SerialPortBackend::with_components(
        Arc::new(MockSerialTransport::default()),
        Arc::new(MockFlashEnvironment::default()),
    );

    let missing_fw = backend.flash(
        &FlashRequest {
            target: "COM3".to_string(),
            firmware_path: tmp.path().join("missing.bin"),
            board: BoardFamily::Esp32,
            tool: FlashToolKind::Esptool,
            baud_rate: None,
            fqbn: None,
            chip: None,
            timeout_ms: 5_000,
        },
        ApplyMode::DryRun,
    );
    assert!(matches!(missing_fw, Err(HwError::NotFound { .. })));

    let dir_fw = backend.flash(
        &FlashRequest {
            target: "COM3".to_string(),
            firmware_path: tmp.path().to_path_buf(),
            board: BoardFamily::Esp32,
            tool: FlashToolKind::Esptool,
            baud_rate: None,
            fqbn: None,
            chip: None,
            timeout_ms: 5_000,
        },
        ApplyMode::DryRun,
    );
    assert!(matches!(dir_fw, Err(HwError::InvalidInput { .. })));
}

#[test]
fn flash_argv_rejects_flag_injection_batch_metachars_bad_baud_and_avrdude_colon() {
    let tmp = TempDir::new().unwrap();
    let good_fw = tmp.path().join("app.bin");
    fs::write(&good_fw, b"firmware-bytes").unwrap();

    let backend = SerialPortBackend::with_components(
        Arc::new(MockSerialTransport::default()),
        Arc::new(MockFlashEnvironment::default()),
    );

    // Leading '-' flag injection in target, chip, fqbn
    assert!(matches!(
        backend.flash(
            &FlashRequest {
                target: "--erase-all".to_string(),
                firmware_path: good_fw.clone(),
                board: BoardFamily::Stm32,
                tool: FlashToolKind::Stm32flash,
                baud_rate: None,
                fqbn: None,
                chip: None,
                timeout_ms: 5_000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::InvalidInput { .. })
    ));

    assert!(matches!(
        backend.flash(
            &FlashRequest {
                target: "COM3".to_string(),
                firmware_path: good_fw.clone(),
                board: BoardFamily::Esp32,
                tool: FlashToolKind::Esptool,
                baud_rate: None,
                fqbn: None,
                chip: Some("--before=no_reset".to_string()),
                timeout_ms: 5_000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::InvalidInput { .. })
    ));

    assert!(matches!(
        backend.flash(
            &FlashRequest {
                target: "COM3".to_string(),
                firmware_path: good_fw.clone(),
                board: BoardFamily::Arduino,
                tool: FlashToolKind::ArduinoCli,
                baud_rate: None,
                fqbn: Some("-v".to_string()),
                chip: None,
                timeout_ms: 5_000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::InvalidInput { .. })
    ));

    // Batch metacharacters rejected
    assert!(matches!(
        backend.flash(
            &FlashRequest {
                target: "COM3&calc".to_string(),
                firmware_path: good_fw.clone(),
                board: BoardFamily::Esp32,
                tool: FlashToolKind::Esptool,
                baud_rate: None,
                fqbn: None,
                chip: None,
                timeout_ms: 5_000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::InvalidInput { .. })
    ));

    // baud_rate == Some(0) rejected
    assert!(matches!(
        backend.flash(
            &FlashRequest {
                target: "COM3".to_string(),
                firmware_path: good_fw.clone(),
                board: BoardFamily::Esp32,
                tool: FlashToolKind::Esptool,
                baud_rate: Some(0),
                fqbn: None,
                chip: None,
                timeout_ms: 5_000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::InvalidInput { .. })
    ));

    // Large write payload truncates preview.details["raw_hex"]
    let big_payload = vec![0xABu8; 1024];
    let dry = backend
        .write(
            &SerialWriteRequest {
                port: "COM3".to_string(),
                baud_rate: 115_200,
                payload: big_payload,
                newline: NewlineMode::None,
                timeout_ms: 1_000,
            },
            ApplyMode::DryRun,
        )
        .unwrap();
    let raw_hex = dry.preview.unwrap().details["raw_hex"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(raw_hex.contains("... (+768 bytes)"));
}

// ============================================================================
// Read-Only Live Smoke Tests (never writes to physical hardware)
// ============================================================================

#[test]
fn live_read_only_enumeration_and_flash_tool_detection_smoke() {
    let backend = SerialPortBackend::new();
    match backend.list_ports() {
        Ok(_ports) => {}
        Err(HwError::Backend { subsystem, .. }) if subsystem == "serial" => {}
        Err(HwError::Unsupported { .. }) => {}
        Err(other) => panic!("unexpected error from live serial list_ports smoke test: {other:?}"),
    }

    let tools = detect_all_flash_tools();
    assert_eq!(tools.len(), 9, "expected 8 external flashers + built-in UF2");
    assert!(tools
        .iter()
        .any(|t| t.tool == FlashToolKind::Uf2 && t.available));
    for expected in [
        FlashToolKind::Esptool,
        FlashToolKind::Avrdude,
        FlashToolKind::ProbeRs,
        FlashToolKind::ArduinoCli,
        FlashToolKind::DfuUtil,
        FlashToolKind::Stm32flash,
        FlashToolKind::Bossac,
        FlashToolKind::Picotool,
    ] {
        assert!(
            tools.iter().any(|t| t.tool == expected),
            "missing flash tool entry for {expected}"
        );
    }
}
