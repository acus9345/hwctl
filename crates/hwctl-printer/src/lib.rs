//! Printer and label composer backend for `hwctl` (Slice S5).
//!
//! Provides [`SystemPrinterBackend`] implementing [`PrinterBackend`] across:
//! - Native Windows Print Spooler (`Win32::Graphics::Printing`) or Unix CUPS/`lp` fallback
//! - Direct raw network printing via `tcp://host[:port]` (default port `9100`)
//! - Atomic local file sink via `file://path` for safe preview/testing
//! - Structured label composition in [`label`] for ZPL II, TSPL, ESC/POS, and plain text

pub mod label;
pub mod spooler;
pub mod transport;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use hwctl_core::device::{resolve_device_for_kind, DeviceKind};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::safety::{
    format_payload_preview, validate_timeout_ms, ActionPreview, ApplyMode, SafetyCheck,
    DEFAULT_IO_TIMEOUT_MS,
};
use hwctl_core::traits::{
    CancelJobRequest, CancelJobResult, LabelRequest, PrintJobInfo, PrintRequest, PrintResult,
    PrinterInfo, PrinterStatus,
};
pub use hwctl_core::traits::PrinterBackend;

use crate::label::{compose_label, MAX_COPIES};
use crate::spooler::{system_spooler, Spooler};
use crate::transport::{
    probe_tcp_status, send_tcp_raw, validate_file_destination, write_file_atomic, PrinterTarget,
};

/// Maximum expanded payload size allowed for a single `print` call (64 MiB).
const MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// System printer backend supporting OS spooler queues, `tcp://host:port`, and `file://path`.
pub struct SystemPrinterBackend {
    spooler: Arc<dyn Spooler>,
    timeout_ms: u64,
}

impl Default for SystemPrinterBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemPrinterBackend {
    /// Create a backend wired to the native OS print spooler with default bounded timeouts.
    pub fn new() -> Self {
        Self {
            spooler: Arc::from(system_spooler()),
            timeout_ms: DEFAULT_IO_TIMEOUT_MS,
        }
    }

    /// Create a backend with a custom [`Spooler`] implementation (useful for unit tests).
    pub fn with_spooler(spooler: Arc<dyn Spooler>) -> Self {
        Self {
            spooler,
            timeout_ms: DEFAULT_IO_TIMEOUT_MS,
        }
    }

    /// Override the bounded I/O timeout (in milliseconds) used for `tcp://` transports.
    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> HwResult<Self> {
        let _ = validate_timeout_ms(timeout_ms)?;
        self.timeout_ms = timeout_ms;
        Ok(self)
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    /// Resolve a spooler selector (canonical `printer:<name>`, exact name, or unique substring)
    /// against the currently enumerated print queues.
    fn resolve_spooler_queue(&self, selector: &str) -> HwResult<PrinterInfo> {
        let printers = self.spooler.list_printers()?;
        let summaries: Vec<_> = printers.iter().map(PrinterInfo::to_device_summary).collect();
        let aliases = BTreeMap::new();
        let matched = resolve_device_for_kind(selector, DeviceKind::Printer, &summaries, &aliases)?;
        printers
            .into_iter()
            .find(|p| p.id == matched.id)
            .ok_or_else(|| HwError::not_found(format!("printer '{selector}' not found")))
    }

    fn expand_copies(payload: &[u8], copies: u32) -> HwResult<Vec<u8>> {
        if payload.is_empty() {
            return Err(HwError::invalid_input_with_hint(
                "print payload cannot be empty",
                "Provide --text, --file, or --hex with non-empty content.",
            ));
        }
        if copies == 0 || copies > MAX_COPIES {
            return Err(HwError::invalid_input_with_hint(
                format!("copies ({copies}) is out of range"),
                format!("Pass copies between 1 and {MAX_COPIES}."),
            ));
        }
        let total = payload.len().saturating_mul(copies as usize);
        if total > MAX_PAYLOAD_BYTES {
            return Err(HwError::invalid_input_with_hint(
                format!("expanded print payload ({total} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)"),
                "Reduce payload size or copy count.",
            ));
        }
        if copies == 1 {
            return Ok(payload.to_vec());
        }
        let mut out = Vec::with_capacity(total);
        for _ in 0..copies {
            out.extend_from_slice(payload);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_bytes(
        &self,
        action: &str,
        raw_target: &str,
        language: hwctl_core::traits::PrinterLanguage,
        payload: &[u8],
        document_name: &str,
        copies: u32,
        rendered_preview: Option<String>,
        mode: ApplyMode,
    ) -> HwResult<PrintResult> {
        let target = PrinterTarget::parse(raw_target)?;

        match target {
            PrinterTarget::File { path } => {
                let _parent = validate_file_destination(&path)?;
                let target_label = format!("file://{}", path.display());
                if mode.is_dry_run() {
                    let preview = ActionPreview::new(
                        action,
                        &target_label,
                        format!(
                            "Write {} bytes ({language}, copies={copies}) atomically to '{}'",
                            payload.len(),
                            path.display()
                        ),
                    )
                    .with_bytes_len(payload.len())
                    .with_payload_preview(format_payload_preview(payload, 256))
                    .with_check(SafetyCheck::pass(
                        "destination_parent",
                        format!("Parent directory exists for '{}'", path.display()),
                    ))
                    .with_check(SafetyCheck::pass(
                        "non_destructive_sink",
                        "file:// target writes to disk only; no physical printer hardware touched.",
                    ))
                    .with_detail("transport", serde_json::json!("file"))
                    .with_detail("language", serde_json::json!(language.as_str()))
                    .with_detail("copies", serde_json::json!(copies))
                    .with_detail("document_name", serde_json::json!(document_name));

                    return Ok(PrintResult {
                        dry_run: true,
                        target: target_label,
                        transport: "file".to_string(),
                        language,
                        bytes_sent: 0,
                        job_id: None,
                        rendered_preview,
                        preview: Some(preview),
                    });
                }

                let written = write_file_atomic(&path, payload)?;
                Ok(PrintResult {
                    dry_run: false,
                    target: target_label,
                    transport: "file".to_string(),
                    language,
                    bytes_sent: written,
                    job_id: None,
                    rendered_preview,
                    preview: None,
                })
            }

            PrinterTarget::Tcp { ref host, port } => {
                let target_label = target.display_target();

                if mode.is_dry_run() {
                    let preview = ActionPreview::new(
                        action,
                        &target_label,
                        format!(
                            "Send {} bytes ({language}, copies={copies}) over raw TCP to {host}:{port}",
                            payload.len()
                        ),
                    )
                    .with_bytes_len(payload.len())
                    .with_payload_preview(format_payload_preview(payload, 256))
                    .with_check(SafetyCheck::pass(
                        "tcp_endpoint_valid",
                        format!("Parsed raw TCP printer endpoint {host}:{port} (timeout {}ms)", self.timeout_ms),
                    ))
                    .with_detail("transport", serde_json::json!("tcp"))
                    .with_detail("host", serde_json::json!(host))
                    .with_detail("port", serde_json::json!(port))
                    .with_detail("language", serde_json::json!(language.as_str()))
                    .with_detail("copies", serde_json::json!(copies));

                    return Ok(PrintResult {
                        dry_run: true,
                        target: target_label,
                        transport: "tcp".to_string(),
                        language,
                        bytes_sent: 0,
                        job_id: None,
                        rendered_preview,
                        preview: Some(preview),
                    });
                }

                let sent = send_tcp_raw(host, port, payload, self.timeout())?;
                Ok(PrintResult {
                    dry_run: false,
                    target: target_label,
                    transport: "tcp".to_string(),
                    language,
                    bytes_sent: sent,
                    job_id: None,
                    rendered_preview,
                    preview: None,
                })
            }

            PrinterTarget::Spooler { selector } => {
                let printer = self.resolve_spooler_queue(&selector)?;
                let transport = self.spooler.transport_name().to_string();

                if mode.is_dry_run() {
                    let preview = ActionPreview::new(
                        action,
                        &printer.id,
                        format!(
                            "Submit {} bytes ({language}, copies={copies}) as RAW document '{document_name}' to printer '{}'",
                            payload.len(),
                            printer.name
                        ),
                    )
                    .with_bytes_len(payload.len())
                    .with_payload_preview(format_payload_preview(payload, 256))
                    .with_check(SafetyCheck::pass(
                        "printer_resolved",
                        format!("Matched OS print queue '{}' (status: {})", printer.name, printer.status),
                    ))
                    .with_detail("transport", serde_json::json!(transport))
                    .with_detail("printer_name", serde_json::json!(printer.name))
                    .with_detail("language", serde_json::json!(language.as_str()))
                    .with_detail("copies", serde_json::json!(copies))
                    .with_detail("document_name", serde_json::json!(document_name));

                    return Ok(PrintResult {
                        dry_run: true,
                        target: printer.id,
                        transport,
                        language,
                        bytes_sent: 0,
                        job_id: None,
                        rendered_preview,
                        preview: Some(preview),
                    });
                }

                let job_id = self
                    .spooler
                    .print_raw(&printer.name, document_name, payload)?;
                Ok(PrintResult {
                    dry_run: false,
                    target: printer.id,
                    transport,
                    language,
                    bytes_sent: payload.len(),
                    job_id,
                    rendered_preview,
                    preview: None,
                })
            }
        }
    }
}

impl PrinterBackend for SystemPrinterBackend {
    fn list_printers(&self) -> HwResult<Vec<PrinterInfo>> {
        self.spooler.list_printers()
    }

    fn status(&self, target: &str) -> HwResult<PrinterStatus> {
        let parsed = PrinterTarget::parse(target)?;
        match parsed {
            PrinterTarget::File { ref path } => {
                let parent_ok = validate_file_destination(path).is_ok();
                Ok(PrinterStatus {
                    name: parsed.display_target(),
                    state: if parent_ok {
                        "ready".to_string()
                    } else {
                        "unavailable".to_string()
                    },
                    ready: parent_ok,
                    jobs_queued: 0,
                    status_flags: vec!["file_sink".to_string()],
                    driver: Some("file".to_string()),
                    port: Some(path.display().to_string()),
                })
            }
            PrinterTarget::Tcp { ref host, port } => {
                let (ready, state) = probe_tcp_status(host, port, self.timeout());
                Ok(PrinterStatus {
                    name: parsed.display_target(),
                    state,
                    ready,
                    jobs_queued: 0,
                    status_flags: vec!["tcp_raw".to_string()],
                    driver: Some("tcp".to_string()),
                    port: Some(format!("{host}:{port}")),
                })
            }
            PrinterTarget::Spooler { selector } => {
                let printer = self.resolve_spooler_queue(&selector)?;
                self.spooler.status(&printer.name)
            }
        }
    }

    fn jobs(&self, target: &str) -> HwResult<Vec<PrintJobInfo>> {
        match PrinterTarget::parse(target)? {
            PrinterTarget::File { .. } | PrinterTarget::Tcp { .. } => Err(HwError::unsupported(
                "direct file:// and tcp:// targets do not have an OS print job queue",
                Some("Pass an OS print spooler queue name from `hwctl printer list`.".to_string()),
            )),
            PrinterTarget::Spooler { selector } => {
                let printer = self.resolve_spooler_queue(&selector)?;
                self.spooler.jobs(&printer.name)
            }
        }
    }

    fn print(&self, req: &PrintRequest, mode: ApplyMode) -> HwResult<PrintResult> {
        let payload = Self::expand_copies(&req.payload, req.copies)?;
        let doc_name = req
            .document_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("hwctl");
        let rendered_preview = Some(format_payload_preview(&payload, 256));

        self.dispatch_bytes(
            "printer.print",
            &req.target,
            req.language,
            &payload,
            doc_name,
            req.copies,
            rendered_preview,
            mode,
        )
    }

    fn print_label(&self, req: &LabelRequest, mode: ApplyMode) -> HwResult<PrintResult> {
        let rendered = compose_label(req)?;
        let doc_name = req
            .title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|t| format!("hwctl-label: {t}"))
            .unwrap_or_else(|| "hwctl-label".to_string());

        self.dispatch_bytes(
            "printer.label",
            &req.target,
            req.language,
            &rendered.bytes,
            &doc_name,
            req.copies,
            Some(rendered.human_preview),
            mode,
        )
    }

    fn cancel_job(&self, req: &CancelJobRequest, mode: ApplyMode) -> HwResult<CancelJobResult> {
        if req.job_id == 0 {
            return Err(HwError::invalid_input_with_hint(
                "job_id must be greater than 0",
                "Run `hwctl printer jobs <target>` to inspect queued job IDs.",
            ));
        }

        match PrinterTarget::parse(&req.target)? {
            PrinterTarget::File { .. } | PrinterTarget::Tcp { .. } => Err(HwError::unsupported(
                "cannot cancel jobs on direct file:// or tcp:// targets",
                Some("Job cancellation is only supported for OS print spooler queues.".to_string()),
            )),
            PrinterTarget::Spooler { selector } => {
                let printer = self.resolve_spooler_queue(&selector)?;

                if mode.is_dry_run() {
                    let preview = ActionPreview::new(
                        "printer.cancel",
                        &printer.id,
                        format!(
                            "Cancel print job #{} on printer '{}'",
                            req.job_id, printer.name
                        ),
                    )
                    .with_check(SafetyCheck::pass(
                        "printer_resolved",
                        format!("Matched OS print queue '{}'", printer.name),
                    ))
                    .with_detail("printer_name", serde_json::json!(printer.name))
                    .with_detail("job_id", serde_json::json!(req.job_id));

                    return Ok(CancelJobResult {
                        dry_run: true,
                        target: printer.id,
                        job_id: req.job_id,
                        cancelled: false,
                        preview: Some(preview),
                    });
                }

                self.spooler.cancel_job(&printer.name, req.job_id)?;
                Ok(CancelJobResult {
                    dry_run: false,
                    target: printer.id,
                    job_id: req.job_id,
                    cancelled: true,
                    preview: None,
                })
            }
        }
    }
}
