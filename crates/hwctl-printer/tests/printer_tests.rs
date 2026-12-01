//! Unit and read-only smoke tests for `hwctl-printer` (Slice S5).
//!
//! All mutating tests use mock spoolers, loopback TCP listeners, or temporary
//! `file://` destinations — never physical printer hardware.

use std::io::Read as _;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use hwctl_core::device::{DeviceKind, DeviceSummary};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::safety::ApplyMode;
use hwctl_core::traits::{
    CancelJobRequest, LabelRequest, PrintJobInfo, PrintRequest, PrinterBackend, PrinterInfo,
    PrinterLanguage, PrinterStatus,
};
use hwctl_printer::label::compose_label;
use hwctl_printer::spooler::{
    decode_win32_job_status, decode_win32_printer_status, is_cups_no_destinations,
    parse_cups_printers, Spooler,
};
use hwctl_printer::transport::{PrinterTarget, DEFAULT_TCP_PRINTER_PORT};
use hwctl_printer::SystemPrinterBackend;
use tempfile::tempdir;

// ============================================================================
// Mock Spooler
// ============================================================================

#[derive(Debug, Clone)]
struct RecordedPrint {
    printer: String,
    document: String,
    payload: Vec<u8>,
}

struct MockSpooler {
    printers: Mutex<Vec<PrinterInfo>>,
    jobs: Mutex<Vec<PrintJobInfo>>,
    printed: Mutex<Vec<RecordedPrint>>,
    cancelled: Mutex<Vec<(String, u32)>>,
    next_job_id: Mutex<u32>,
}

impl MockSpooler {
    fn sample() -> Arc<Self> {
        Arc::new(Self {
            printers: Mutex::new(vec![
                PrinterInfo {
                    id: DeviceSummary::canonical_id(DeviceKind::Printer, "Zebra ZD421 Label"),
                    name: "Zebra ZD421 Label".to_string(),
                    driver: Some("ZDesigner ZD421-203dpi ZPL".to_string()),
                    port: Some("USB001".to_string()),
                    status: "ready".to_string(),
                    is_default: true,
                    is_shared: false,
                    location: Some("Lab Bench".to_string()),
                },
                PrinterInfo {
                    id: DeviceSummary::canonical_id(DeviceKind::Printer, "Brother QL-800 Label"),
                    name: "Brother QL-800 Label".to_string(),
                    driver: Some("Brother QL-800".to_string()),
                    port: Some("USB002".to_string()),
                    status: "paused".to_string(),
                    is_default: false,
                    is_shared: true,
                    location: Some("Desk".to_string()),
                },
            ]),
            jobs: Mutex::new(vec![
                PrintJobInfo {
                    job_id: 7,
                    printer: "Zebra ZD421 Label".to_string(),
                    document: "shipping-label".to_string(),
                    status: "printing".to_string(),
                    owner: Some("alice".to_string()),
                    pages_printed: 0,
                    total_pages: 1,
                    size_bytes: Some(512),
                },
                PrintJobInfo {
                    job_id: 8,
                    printer: "Zebra ZD421 Label".to_string(),
                    document: "asset-tag".to_string(),
                    status: "queued".to_string(),
                    owner: Some("bob".to_string()),
                    pages_printed: 0,
                    total_pages: 2,
                    size_bytes: Some(1024),
                },
            ]),
            printed: Mutex::new(Vec::new()),
            cancelled: Mutex::new(Vec::new()),
            next_job_id: Mutex::new(100),
        })
    }

    fn print_count(&self) -> usize {
        self.printed.lock().expect("lock").len()
    }

    fn cancel_count(&self) -> usize {
        self.cancelled.lock().expect("lock").len()
    }
}

impl Spooler for MockSpooler {
    fn transport_name(&self) -> &'static str {
        "mock-spooler"
    }

    fn list_printers(&self) -> HwResult<Vec<PrinterInfo>> {
        Ok(self.printers.lock().expect("lock").clone())
    }

    fn status(&self, printer_name: &str) -> HwResult<PrinterStatus> {
        let printers = self.printers.lock().expect("lock");
        let p = printers
            .iter()
            .find(|p| p.name == printer_name)
            .ok_or_else(|| HwError::not_found(format!("printer '{printer_name}' not found")))?;
        let jobs = self.jobs.lock().expect("lock");
        let queued = jobs.iter().filter(|j| j.printer == printer_name).count() as u32;
        let ready = p.status == "ready";
        let flags = if ready {
            Vec::new()
        } else {
            vec![p.status.clone()]
        };
        Ok(PrinterStatus {
            name: p.name.clone(),
            state: p.status.clone(),
            ready,
            jobs_queued: queued,
            status_flags: flags,
            driver: p.driver.clone(),
            port: p.port.clone(),
        })
    }

    fn jobs(&self, printer_name: &str) -> HwResult<Vec<PrintJobInfo>> {
        let jobs = self.jobs.lock().expect("lock");
        Ok(jobs
            .iter()
            .filter(|j| j.printer == printer_name)
            .cloned()
            .collect())
    }

    fn print_raw(
        &self,
        printer_name: &str,
        document_name: &str,
        payload: &[u8],
    ) -> HwResult<Option<u32>> {
        let mut next_id = self.next_job_id.lock().expect("lock");
        let id = *next_id;
        *next_id += 1;

        self.printed.lock().expect("lock").push(RecordedPrint {
            printer: printer_name.to_string(),
            document: document_name.to_string(),
            payload: payload.to_vec(),
        });
        Ok(Some(id))
    }

    fn cancel_job(&self, printer_name: &str, job_id: u32) -> HwResult<()> {
        let mut jobs = self.jobs.lock().expect("lock");
        let before = jobs.len();
        jobs.retain(|j| !(j.printer == printer_name && j.job_id == job_id));
        if jobs.len() == before {
            return Err(HwError::not_found(format!(
                "job #{job_id} not found on '{printer_name}'"
            )));
        }
        self.cancelled
            .lock()
            .expect("lock")
            .push((printer_name.to_string(), job_id));
        Ok(())
    }
}

fn sample_label_request(target: &str, language: PrinterLanguage) -> LabelRequest {
    LabelRequest {
        target: target.to_string(),
        language,
        title: Some("ESP32-S3 DevKit".to_string()),
        lines: vec!["SN: 00112233".to_string(), "Lab Shelf B2".to_string()],
        barcode: Some("HW-2026-0042".to_string()),
        qr: Some("https://qlinter.org/hw/0042".to_string()),
        width_mm: 50,
        height_mm: 30,
        copies: 2,
        cut: true,
    }
}

// ============================================================================
// Label Composer Tests (ZPL II, TSPL, ESC/POS, Text)
// ============================================================================

#[test]
fn compose_zpl_full_label_and_preview() {
    let req = sample_label_request("file://out.zpl", PrinterLanguage::Zpl);
    let rendered = compose_label(&req).expect("zpl compose");
    let zpl = std::str::from_utf8(&rendered.bytes).expect("utf8 zpl");

    assert!(zpl.starts_with("^XA\n"));
    assert!(zpl.contains("^CI28\n"));
    assert!(zpl.contains("^PW400\n")); // 50mm * 8 dots/mm
    assert!(zpl.contains("^LL240\n")); // 30mm * 8 dots/mm
    assert!(zpl.contains("^MMC\n"));
    assert!(zpl.contains("^FDESP32-S3 DevKit^FS"));
    assert!(zpl.contains("^FDSN: 00112233^FS"));
    assert!(zpl.contains("^FDLab Shelf B2^FS"));
    assert!(zpl.contains("^BCN,50,Y,N,N^FDHW-2026-0042^FS"));
    assert!(zpl.contains("^BQN,2,4^FDQA,https://qlinter.org/hw/0042^FS"));
    assert!(zpl.contains("^PQ2,0,1,Y\n"));
    assert!(zpl.ends_with("^XZ\n"));

    assert!(rendered.human_preview.contains("50x30mm"));
    assert!(rendered.human_preview.contains("copies=2"));
    assert!(rendered.human_preview.contains("ESP32-S3 DevKit"));
    assert!(rendered.human_preview.contains("^XA"));
}

#[test]
fn compose_zpl_escapes_command_injection_characters() {
    let req = LabelRequest {
        target: "file://out.zpl".to_string(),
        language: PrinterLanguage::Zpl,
        title: Some("Bad^XZ~DG\\Title\r\n^XA".to_string()),
        lines: Vec::new(),
        barcode: None,
        qr: Some("https://example.com/?a=1^b=2".to_string()),
        width_mm: 50,
        height_mm: 30,
        copies: 1,
        cut: false,
    };
    let rendered = compose_label(&req).expect("zpl compose");
    let zpl = std::str::from_utf8(&rendered.bytes).expect("utf8 zpl");

    assert!(!zpl.contains("^MMC"));
    // Must escape ^, ~, \ with ^FH\ hex escapes and never contain an injected ^XZ mid-stream.
    assert!(zpl.contains("^FH\\^FDBad\\5EXZ\\7EDG\\5CTitle  \\5EXA^FS"));
    assert!(zpl.contains("^BQN,2,4^FH\\^FDQA,https://example.com/?a=1\\5Eb=2^FS"));
    assert_eq!(zpl.matches("^XZ").count(), 1);
}

#[test]
fn compose_tspl_full_label() {
    let req = sample_label_request("file://out.tspl", PrinterLanguage::Tspl);
    let rendered = compose_label(&req).expect("tspl compose");
    let tspl = std::str::from_utf8(&rendered.bytes).expect("utf8 tspl");

    assert!(tspl.starts_with("SIZE 50 mm, 30 mm\r\n"));
    assert!(tspl.contains("GAP 2 mm, 0 mm\r\n"));
    assert!(tspl.contains("DIRECTION 1\r\n"));
    assert!(tspl.contains("CLS\r\n"));
    assert!(tspl.contains("SET CUTTER 1\r\n"));
    assert!(tspl.contains("TEXT 16,16,\"3\",0,1,1,\"ESP32-S3 DevKit\"\r\n"));
    assert!(tspl.contains("BARCODE 16,108,\"128\",56,1,0,2,2,\"HW-2026-0042\"\r\n"));
    assert!(tspl.contains("QRCODE 16,192,M,4,A,0,\"https://qlinter.org/hw/0042\"\r\n"));
    assert!(tspl.ends_with("PRINT 2,1\r\n"));
}

#[test]
fn compose_tspl_escapes_quotes_and_newlines() {
    let req = LabelRequest {
        target: "file://out.tspl".to_string(),
        language: PrinterLanguage::Tspl,
        title: Some("Line \"A\"\r\nPRINT 99,1".to_string()),
        lines: Vec::new(),
        barcode: None,
        qr: None,
        width_mm: 40,
        height_mm: 20,
        copies: 1,
        cut: false,
    };
    let rendered = compose_label(&req).expect("tspl compose");
    let tspl = std::str::from_utf8(&rendered.bytes).expect("utf8 tspl");

    assert!(!tspl.contains("SET CUTTER"));
    assert!(tspl.contains("\"Line \\\"A\\\"  PRINT 99,1\""));
    assert_eq!(tspl.matches("\r\nPRINT ").count(), 1);
}

#[test]
fn compose_escpos_commands_copies_and_cut() {
    let req = sample_label_request("file://out.bin", PrinterLanguage::EscPos);
    let rendered = compose_label(&req).expect("escpos compose");
    let bytes = &rendered.bytes;

    // Must start with ESC @ (initialize) and contain two copies.
    assert_eq!(&bytes[..2], &[0x1B, 0x40]);
    let init_count = bytes.windows(2).filter(|w| *w == [0x1B, 0x40]).count();
    assert_eq!(init_count, 2);

    // Bold + double size header, Code128 `{B` prefix, QR store + print, partial cut.
    assert!(bytes.windows(3).any(|w| w == [0x1B, 0x45, 0x01]));
    assert!(bytes.windows(3).any(|w| w == [0x1D, 0x21, 0x11]));
    assert!(bytes.windows(3).any(|w| w == [0x1D, 0x6B, 73]));
    assert!(bytes.windows(2).any(|w| w == b"{B"));
    assert!(bytes
        .windows(8)
        .any(|w| w == [0x1D, 0x28, 0x6B, 0x03, 0x00, 0x31, 0x51, 0x30]));
    assert!(bytes.ends_with(&[0x1D, 0x56, 0x42, 0x00]));
}

#[test]
fn compose_text_label() {
    let req = sample_label_request("file://out.txt", PrinterLanguage::Text);
    let rendered = compose_label(&req).expect("text compose");
    let txt = std::str::from_utf8(&rendered.bytes).expect("utf8 text");

    assert_eq!(txt.matches("ESP32-S3 DevKit").count(), 2);
    assert!(txt.contains("[CODE128: HW-2026-0042]"));
    assert!(txt.contains("[QR: https://qlinter.org/hw/0042]"));
    assert!(txt.contains("--- CUT ---"));
}

#[test]
fn compose_label_validation_errors() {
    let mut raw_req = sample_label_request("file://out.raw", PrinterLanguage::Raw);
    assert!(matches!(
        compose_label(&raw_req),
        Err(HwError::InvalidInput { .. })
    ));

    raw_req.language = PrinterLanguage::Zpl;
    raw_req.title = None;
    raw_req.lines.clear();
    raw_req.barcode = None;
    raw_req.qr = None;
    assert!(matches!(
        compose_label(&raw_req),
        Err(HwError::InvalidInput { .. })
    ));

    let mut bad_dim = sample_label_request("file://out.zpl", PrinterLanguage::Zpl);
    bad_dim.width_mm = 0;
    assert!(matches!(
        compose_label(&bad_dim),
        Err(HwError::InvalidInput { .. })
    ));

    let mut bad_copies = sample_label_request("file://out.zpl", PrinterLanguage::Zpl);
    bad_copies.copies = 0;
    assert!(matches!(
        compose_label(&bad_copies),
        Err(HwError::InvalidInput { .. })
    ));

    let mut bad_barcode = sample_label_request("file://out.zpl", PrinterLanguage::Zpl);
    bad_barcode.barcode = Some("非ASCII".to_string());
    assert!(matches!(
        compose_label(&bad_barcode),
        Err(HwError::InvalidInput { .. })
    ));
}

// ============================================================================
// Transport Parsing, file:// End-to-End & Loopback TCP:9100 Tests
// ============================================================================

#[test]
fn parse_targets_tcp_file_and_spooler() {
    assert_eq!(
        PrinterTarget::parse("tcp://192.168.1.50").unwrap(),
        PrinterTarget::Tcp {
            host: "192.168.1.50".to_string(),
            port: DEFAULT_TCP_PRINTER_PORT,
        }
    );
    assert_eq!(
        PrinterTarget::parse("TCP://zebra.local:9101").unwrap(),
        PrinterTarget::Tcp {
            host: "zebra.local".to_string(),
            port: 9101,
        }
    );
    assert_eq!(
        PrinterTarget::parse("tcp://[::1]").unwrap(),
        PrinterTarget::Tcp {
            host: "::1".to_string(),
            port: 9100,
        }
    );
    assert_eq!(
        PrinterTarget::parse("tcp://[::1]:9200").unwrap(),
        PrinterTarget::Tcp {
            host: "::1".to_string(),
            port: 9200,
        }
    );
    assert!(PrinterTarget::parse("tcp://").is_err());
    assert!(PrinterTarget::parse("tcp://host:0").is_err());
    assert!(PrinterTarget::parse("tcp://host:notaport").is_err());

    let parsed_file = PrinterTarget::parse("file:///C:/temp/my%20label.zpl").unwrap();
    match parsed_file {
        PrinterTarget::File { path } => {
            assert_eq!(path.to_string_lossy(), "C:/temp/my label.zpl");
        }
        other => panic!("expected File target, got {other:?}"),
    }

    assert!(PrinterTarget::parse("file://bad\0path").is_err());
    assert!(PrinterTarget::parse("   ").is_err());
    assert_eq!(
        PrinterTarget::parse("printer:Microsoft Print to PDF").unwrap(),
        PrinterTarget::Spooler {
            selector: "printer:Microsoft Print to PDF".to_string(),
        }
    );
}

#[test]
fn file_sink_dry_run_writes_nothing_and_apply_writes_atomically() {
    let dir = tempdir().expect("tempdir");
    let out_path = dir.path().join("test-label.zpl");
    let target = format!("file://{}", out_path.display());

    let backend = SystemPrinterBackend::with_spooler(MockSpooler::sample());
    let req = sample_label_request(&target, PrinterLanguage::Zpl);

    // Dry-run must NOT create the file.
    let dry = backend
        .print_label(&req, ApplyMode::DryRun)
        .expect("dry run label");
    assert!(dry.dry_run);
    assert_eq!(dry.transport, "file");
    assert_eq!(dry.bytes_sent, 0);
    assert!(dry.preview.is_some());
    assert!(dry
        .rendered_preview
        .as_deref()
        .is_some_and(|p| p.contains("^XA") && p.contains("ESP32-S3 DevKit")));
    assert!(!out_path.exists(), "dry-run must not write any file");

    // Apply writes the exact composed ZPL atomically.
    let applied = backend
        .print_label(&req, ApplyMode::Apply)
        .expect("apply label");
    assert!(!applied.dry_run);
    assert_eq!(applied.transport, "file");
    assert!(applied.bytes_sent > 0);
    assert!(applied.preview.is_none());
    assert!(out_path.exists());

    let disk_bytes = std::fs::read(&out_path).expect("read written zpl");
    let expected = compose_label(&req).expect("expected zpl").bytes;
    assert_eq!(disk_bytes, expected);
    assert_eq!(applied.bytes_sent, expected.len());

    // Read-only status on file:// reports ready.
    let st = backend.status(&target).expect("file status");
    assert!(st.ready);
    assert_eq!(st.state, "ready");
}

#[test]
fn loopback_tcp_dry_run_and_apply_delivery() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let target = format!("tcp://127.0.0.1:{port}");

    let backend = SystemPrinterBackend::with_spooler(MockSpooler::sample())
        .with_timeout_ms(2_000)
        .expect("valid timeout");
    let req = sample_label_request(&target, PrinterLanguage::Tspl);

    // Dry-run never opens a connection.
    let dry = backend
        .print_label(&req, ApplyMode::DryRun)
        .expect("tcp dry run");
    assert!(dry.dry_run);
    assert_eq!(dry.transport, "tcp");
    assert_eq!(dry.bytes_sent, 0);
    assert!(dry.preview.is_some());

    // Spawn receiver for one apply connection.
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept");
        let mut received = Vec::new();
        sock.read_to_end(&mut received).expect("read_to_end");
        received
    });

    let applied = backend
        .print_label(&req, ApplyMode::Apply)
        .expect("tcp apply");
    let received = handle.join().expect("server thread");

    let expected = compose_label(&req).expect("expected tspl").bytes;
    assert!(!applied.dry_run);
    assert_eq!(applied.transport, "tcp");
    assert_eq!(applied.bytes_sent, expected.len());
    assert_eq!(received, expected);
}

// ============================================================================
// Mock Spooler Status / Jobs / Print / Cancel Tests
// ============================================================================

#[test]
fn mock_spooler_list_status_jobs_and_selector_resolution() {
    let spooler = MockSpooler::sample();
    let backend = SystemPrinterBackend::with_spooler(spooler);

    let printers = backend.list_printers().expect("list printers");
    assert_eq!(printers.len(), 2);
    assert_eq!(printers[0].id, "printer:Zebra ZD421 Label");

    // Unique substring match.
    let st = backend.status("ZD421").expect("status by substring");
    assert_eq!(st.name, "Zebra ZD421 Label");
    assert!(st.ready);
    assert_eq!(st.jobs_queued, 2);

    // Exact canonical ID match.
    let brother = backend
        .status("printer:Brother QL-800 Label")
        .expect("status by id");
    assert!(!brother.ready);
    assert_eq!(brother.state, "paused");

    // Ambiguous substring returns AmbiguousDevice.
    let amb = backend.status("Label");
    assert!(matches!(amb, Err(HwError::AmbiguousDevice { .. })));

    // Missing queue returns NotFound.
    let missing = backend.status("NonExistentPrinter");
    assert!(matches!(missing, Err(HwError::NotFound { .. })));

    // Jobs list.
    let jobs = backend.jobs("ZD421").expect("jobs");
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].job_id, 7);
    assert_eq!(jobs[1].job_id, 8);

    // Direct targets do not support spooler jobs.
    assert!(matches!(
        backend.jobs("tcp://127.0.0.1:9100"),
        Err(HwError::Unsupported { .. })
    ));
}

#[test]
fn mock_spooler_print_and_cancel_dry_run_gating() {
    let spooler = MockSpooler::sample();
    let backend = SystemPrinterBackend::with_spooler(Arc::clone(&spooler) as Arc<dyn Spooler>);

    let print_req = PrintRequest {
        target: "ZD421".to_string(),
        language: PrinterLanguage::Raw,
        payload: b"^XA^FDHello^FS^XZ\n".to_vec(),
        document_name: Some("unit-test-doc".to_string()),
        copies: 2,
    };

    // Dry-run print must NOT invoke spooler.
    let dry_print = backend
        .print(&print_req, ApplyMode::DryRun)
        .expect("dry print");
    assert!(dry_print.dry_run);
    assert_eq!(dry_print.bytes_sent, 0);
    assert!(dry_print.job_id.is_none());
    assert!(dry_print.preview.is_some());
    assert_eq!(spooler.print_count(), 0);

    // Apply print invokes spooler with expanded copies and returns job_id.
    let applied_print = backend
        .print(&print_req, ApplyMode::Apply)
        .expect("apply print");
    assert!(!applied_print.dry_run);
    assert_eq!(applied_print.transport, "mock-spooler");
    assert_eq!(applied_print.job_id, Some(100));
    assert_eq!(applied_print.bytes_sent, print_req.payload.len() * 2);
    assert_eq!(spooler.print_count(), 1);
    {
        let recorded = spooler.printed.lock().expect("lock");
        assert_eq!(recorded[0].printer, "Zebra ZD421 Label");
        assert_eq!(recorded[0].document, "unit-test-doc");
        assert_eq!(
            recorded[0].payload,
            b"^XA^FDHello^FS^XZ\n^XA^FDHello^FS^XZ\n"
        );
    }

    // Dry-run cancel must NOT remove the job.
    let cancel_req = CancelJobRequest {
        target: "ZD421".to_string(),
        job_id: 7,
    };
    let dry_cancel = backend
        .cancel_job(&cancel_req, ApplyMode::DryRun)
        .expect("dry cancel");
    assert!(dry_cancel.dry_run);
    assert!(!dry_cancel.cancelled);
    assert!(dry_cancel.preview.is_some());
    assert_eq!(spooler.cancel_count(), 0);
    assert_eq!(backend.jobs("ZD421").unwrap().len(), 2);

    // Apply cancel removes job #7.
    let applied_cancel = backend
        .cancel_job(&cancel_req, ApplyMode::Apply)
        .expect("apply cancel");
    assert!(!applied_cancel.dry_run);
    assert!(applied_cancel.cancelled);
    assert!(applied_cancel.preview.is_none());
    assert_eq!(spooler.cancel_count(), 1);
    let remaining = backend.jobs("ZD421").unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].job_id, 8);

    // Reject job_id 0 and direct targets for cancel.
    assert!(matches!(
        backend.cancel_job(
            &CancelJobRequest {
                target: "ZD421".to_string(),
                job_id: 0,
            },
            ApplyMode::DryRun,
        ),
        Err(HwError::InvalidInput { .. })
    ));
    assert!(matches!(
        backend.cancel_job(
            &CancelJobRequest {
                target: "file://out.zpl".to_string(),
                job_id: 1,
            },
            ApplyMode::DryRun,
        ),
        Err(HwError::Unsupported { .. })
    ));
}

#[test]
fn win32_status_and_job_flag_decoders() {
    let (state, ready, flags) = decode_win32_printer_status(0, 0);
    assert_eq!(state, "ready");
    assert!(ready);
    assert!(flags.is_empty());

    let (state, ready, flags) = decode_win32_printer_status(0x0000_0001 | 0x0000_0010, 0);
    assert_eq!(state, "paused");
    assert!(!ready);
    assert_eq!(flags, vec!["paused", "paper_out"]);

    let (state, ready, flags) = decode_win32_printer_status(0, 0x0000_0400);
    assert_eq!(state, "offline");
    assert!(!ready);
    assert_eq!(flags, vec!["offline"]);

    assert_eq!(decode_win32_job_status(0, None), "queued");
    assert_eq!(decode_win32_job_status(0x0000_0010, None), "printing");
    assert_eq!(
        decode_win32_job_status(0x0000_0001 | 0x0000_0040, None),
        "paused,paperout"
    );
    assert_eq!(
        decode_win32_job_status(0x0000_0010, Some("Custom Spooler State")),
        "Custom Spooler State"
    );
}

#[test]
fn code128_escaping_empty_qr_and_payload_cap() {
    // ZPL Code128 escapes '>' as '>0' and combines with '^FH\' when '^' is present
    let zpl = compose_label(&LabelRequest {
        target: "file://out.zpl".into(),
        language: PrinterLanguage::Zpl,
        title: None,
        lines: vec![],
        barcode: Some("A>B^C".into()),
        qr: None,
        width_mm: 50,
        height_mm: 30,
        copies: 1,
        cut: false,
    })
    .unwrap();
    let zpl_text = String::from_utf8(zpl.bytes).unwrap();
    assert!(
        zpl_text.contains("^FH\\^FDA>0B\\5EC^FS"),
        "unexpected ZPL Code128 output:\n{zpl_text}"
    );

    // ESC/POS Code128 escapes '{' as '{{' and adjusts total_len byte
    let esc = compose_label(&LabelRequest {
        target: "file://out.bin".into(),
        language: PrinterLanguage::EscPos,
        title: None,
        lines: vec![],
        barcode: Some("A{B".into()),
        qr: None,
        width_mm: 50,
        height_mm: 30,
        copies: 1,
        cut: false,
    })
    .unwrap();
    // GS k 73 <len=6> { B A { { B   (prefix "{B" = 2 + escaped "A{{B" = 4 => 6)
    let expected_seq = [0x1D, 0x6B, 73, 6, b'{', b'B', b'A', b'{', b'{', b'B'];
    assert!(
        esc.bytes.windows(expected_seq.len()).any(|w| w == expected_seq),
        "expected escaped ESC/POS Code128 sequence in {:02x?}",
        esc.bytes
    );

    // Empty --qr rejected even when --title is populated
    assert!(matches!(
        compose_label(&LabelRequest {
            target: "file://out.zpl".into(),
            language: PrinterLanguage::Zpl,
            title: Some("Valid Title".into()),
            lines: vec![],
            barcode: None,
            qr: Some("   ".into()),
            width_mm: 50,
            height_mm: 30,
            copies: 1,
            cut: false,
        }),
        Err(HwError::InvalidInput { .. })
    ));

    // Composed label exceeding MAX_PAYLOAD_BYTES is rejected before allocating copies
    let huge_line = "X".repeat(100_000);
    assert!(matches!(
        compose_label(&LabelRequest {
            target: "file://out.txt".into(),
            language: PrinterLanguage::Text,
            title: Some("Huge".into()),
            lines: vec![huge_line],
            barcode: None,
            qr: None,
            width_mm: 50,
            height_mm: 30,
            copies: 1_000, // ~100 MiB > 64 MiB MAX_PAYLOAD_BYTES
            cut: false,
        }),
        Err(HwError::InvalidInput { .. })
    ));
}

// ============================================================================
// Read-Only Live OS Print Spooler Smoke Test
// ============================================================================

#[test]
fn cups_no_destinations_and_parser_work_cross_platform() {
    assert!(is_cups_no_destinations("lpstat: No destinations added."));
    assert!(is_cups_no_destinations(
        "'lpstat' exited with exit status: 1: lpstat: No destinations added."
    ));
    assert!(!is_cups_no_destinations(
        "'lpstat' exited with exit status: 1: lpstat: Unable to connect to server."
    ));

    let list_out = "\
printer Zebra_ZD420 is idle.  enabled since Mon 01 Dec 2026 09:00:00 AM UTC
printer Office_Laser printing Office_Laser-42.  enabled since Mon 01 Dec 2026 09:01:00 AM UTC
printer Old_Thermal disabled since Sun 30 Nov 2026 04:00:00 PM UTC -
\treason unknown
";
    let default_out = "system default destination: Zebra_ZD420\n";
    let printers = parse_cups_printers(list_out, default_out);
    assert_eq!(printers.len(), 3);

    assert_eq!(printers[0].id, "printer:Zebra_ZD420");
    assert_eq!(printers[0].status, "ready");
    assert!(printers[0].is_default);

    assert_eq!(printers[1].id, "printer:Office_Laser");
    assert_eq!(printers[1].status, "printing");
    assert!(!printers[1].is_default);

    assert_eq!(printers[2].id, "printer:Old_Thermal");
    assert_eq!(printers[2].status, "disabled");
    assert!(!printers[2].is_default);

    let empty = parse_cups_printers("", "no system default destination\n");
    assert!(empty.is_empty());
}

#[test]
fn live_readonly_list_printers_smoke() {
    let backend = SystemPrinterBackend::new();
    let printers = match backend.list_printers() {
        Ok(printers) => printers,
        Err(HwError::Unsupported { .. }) => return,
        Err(HwError::Backend { subsystem, .. }) if subsystem == "printer" => {
            // Headless CI runners without a running CUPS daemon may fail `lpstat` with a backend error.
            return;
        }
        Err(other) => panic!("unexpected error from live list_printers smoke test: {other:?}"),
    };

    for printer in &printers {
        assert!(
            printer.id.starts_with("printer:"),
            "expected canonical printer id, got {}",
            printer.id
        );
        assert!(!printer.name.is_empty());
    }

    // Exercise read-only status & jobs on the first discovered queue if present (never writes).
    if let Some(first) = printers.first() {
        let st = backend
            .status(&first.id)
            .expect("read-only status on live printer");
        assert_eq!(st.name, first.name);
        let _jobs = backend
            .jobs(&first.id)
            .expect("read-only jobs on live printer");
    }
}
