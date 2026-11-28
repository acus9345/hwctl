//! Human-readable table formatting and JSON `Envelope` rendering.

use std::fmt::Write as _;

use hwctl_core::envelope::{Envelope, HwError};
use hwctl_core::safety::ActionPreview;

use crate::app::{CommandOutput, ExecutionOutcome};

/// Render an `ExecutionOutcome` as JSON envelope or concise human text.
pub fn render_outcome(outcome: &ExecutionOutcome, json: bool) -> String {
    if json {
        let env = if outcome.dry_run {
            Envelope::dry_run(outcome.command, &outcome.output)
        } else {
            Envelope::ok(outcome.command, &outcome.output)
        }
        .with_warnings(outcome.warnings.clone());
        serde_json::to_string_pretty(&env).unwrap_or_else(|e| {
            format!(
                "{{\"v\":1,\"ok\":false,\"command\":\"{}\",\"dry_run\":false,\"error\":{{\"code\":\"IO_ERROR\",\"message\":\"{}\"}},\"warnings\":[]}}",
                outcome.command, e
            )
        })
    } else {
        let mut out = render_human(&outcome.output);
        if !outcome.warnings.is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            for w in &outcome.warnings {
                let _ = writeln!(out, "warning: {w}");
            }
        }
        out
    }
}

/// Render an `HwError` as JSON envelope (stdout) or concise human error message.
pub fn render_error(command: &str, err: &HwError, json: bool) -> String {
    if json {
        let env = Envelope::<()>::error(command, err);
        serde_json::to_string_pretty(&env).unwrap_or_else(|e| {
            format!(
                "{{\"v\":1,\"ok\":false,\"command\":\"{command}\",\"dry_run\":false,\"error\":{{\"code\":\"IO_ERROR\",\"message\":\"{e}\"}},\"warnings\":[]}}"
            )
        })
    } else {
        let body = err.to_error_body();
        let mut out = format!("error [{}]: {}", body.code, body.message);
        if !body.candidates.is_empty() {
            let _ = write!(out, "\ncandidates:\n");
            for c in &body.candidates {
                let _ = writeln!(out, "  - {c}");
            }
        }
        if let Some(hint) = body.hint {
            let _ = write!(out, "\nhint: {hint}");
        }
        out
    }
}

fn render_human(output: &CommandOutput) -> String {
    match output {
        CommandOutput::Devices(devices) => {
            if devices.is_empty() {
                return "No devices found.".to_string();
            }
            let mut rows = Vec::with_capacity(devices.len() + 1);
            rows.push(vec![
                "KIND".to_string(),
                "ID".to_string(),
                "NAME".to_string(),
                "HINT".to_string(),
            ]);
            for d in devices {
                let hint = d
                    .board_hint
                    .clone()
                    .or_else(|| d.manufacturer.clone())
                    .or_else(|| d.metadata.get("status").cloned())
                    .or_else(|| d.metadata.get("role").cloned())
                    .unwrap_or_else(|| "-".to_string());
                rows.push(vec![
                    d.kind.to_string(),
                    d.id.clone(),
                    d.name.clone(),
                    hint,
                ]);
            }
            format_table(&rows)
        }

        CommandOutput::Doctor(report) => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "Config: {} ({} alias(es))",
                report.config_path, report.aliases_count
            );
            let rows = vec![
                vec![
                    "SUBSYSTEM".to_string(),
                    "STATUS".to_string(),
                    "COUNT".to_string(),
                    "DETAIL".to_string(),
                ],
                health_row("serial", &report.serial),
                health_row("usb", &report.usb),
                health_row("ble", &report.ble),
                health_row("printer", &report.printer),
            ];
            out.push_str(&format_table(&rows));
            out.push('\n');

            let available_tools: Vec<String> = report
                .flash_tools
                .iter()
                .filter(|t| t.available)
                .map(|t| t.tool.to_string())
                .collect();
            let _ = writeln!(
                out,
                "Flash tools: {}",
                if available_tools.is_empty() {
                    "none detected".to_string()
                } else {
                    available_tools.join(", ")
                }
            );
            if !report.uf2_drives.is_empty() {
                let paths: Vec<&str> = report.uf2_drives.iter().map(|d| d.path.as_str()).collect();
                let _ = writeln!(out, "UF2 drives: {}", paths.join(", "));
            }
            out.trim_end().to_string()
        }

        CommandOutput::AliasList(list) => {
            if list.aliases.is_empty() {
                return format!("No aliases configured ({}).", list.config_path);
            }
            let mut rows = vec![vec!["ALIAS".to_string(), "TARGET".to_string()]];
            for (k, v) in &list.aliases {
                rows.push(vec![k.clone(), v.clone()]);
            }
            format_table(&rows)
        }

        CommandOutput::AliasMutation(m) => {
            if let Some(ref target) = m.target {
                format!("Alias '{}' -> '{}' saved to {}", m.name, target, m.config_path)
            } else if m.removed {
                format!("Alias '{}' removed from {}", m.name, m.config_path)
            } else {
                format!("Alias '{}' was not set.", m.name)
            }
        }

        CommandOutput::SerialPorts(ports) => {
            if ports.is_empty() {
                return "No serial ports found.".to_string();
            }
            let mut rows = vec![vec![
                "ID".to_string(),
                "PORT".to_string(),
                "VID:PID".to_string(),
                "PRODUCT".to_string(),
                "BOARD".to_string(),
            ]];
            for p in ports {
                let vp = match (p.vid, p.pid) {
                    (Some(v), Some(pid)) => format!("{v:04x}:{pid:04x}"),
                    _ => "-".to_string(),
                };
                rows.push(vec![
                    p.id.clone(),
                    p.port_name.clone(),
                    vp,
                    p.product.clone().unwrap_or_else(|| "-".to_string()),
                    p.board_hint.clone().unwrap_or_else(|| "-".to_string()),
                ]);
            }
            format_table(&rows)
        }

        CommandOutput::SerialPort(p) => {
            let vp = match (p.vid, p.pid) {
                (Some(v), Some(pid)) => format!("{v:04x}:{pid:04x}"),
                _ => "-".to_string(),
            };
            format!(
                "ID: {}\nPort: {}\nVID:PID: {}\nManufacturer: {}\nProduct: {}\nSerial: {}\nBoard: {}\nFlash tool: {}",
                p.id,
                p.port_name,
                vp,
                p.manufacturer.as_deref().unwrap_or("-"),
                p.product.as_deref().unwrap_or("-"),
                p.serial_number.as_deref().unwrap_or("-"),
                p.board_hint.as_deref().unwrap_or("-"),
                p.default_flash_tool.as_deref().unwrap_or("-")
            )
        }

        CommandOutput::SerialRead(r) => {
            let mut out = format!(
                "Port: {} @ {} baud | {} bytes | mode: {} | stopped: {} ({}ms)\n",
                r.port,
                r.baud_rate,
                r.bytes_read,
                r.parsed.detected_mode,
                r.stopped_reason,
                r.elapsed_ms
            );
            for reading in &r.parsed.readings {
                let _ = writeln!(out, "  {}", reading.raw);
            }
            out.trim_end().to_string()
        }

        CommandOutput::SerialWrite(r) => {
            if let Some(ref preview) = r.preview {
                render_preview(preview)
            } else {
                format!("Wrote {} bytes to {}.", r.bytes_written, r.port)
            }
        }

        CommandOutput::SerialQuery(r) => {
            if let Some(ref preview) = r.preview {
                render_preview(preview)
            } else if let Some(ref resp) = r.response {
                format!(
                    "Sent {} bytes to {}; received {} bytes ({}):\n{}",
                    r.bytes_sent,
                    r.port,
                    resp.bytes_read,
                    resp.stopped_reason,
                    resp.raw_text.as_deref().unwrap_or(&resp.raw_hex)
                )
            } else {
                format!("Sent {} bytes to {}.", r.bytes_sent, r.port)
            }
        }

        CommandOutput::SerialReset(r) => {
            if let Some(ref preview) = r.preview {
                render_preview(preview)
            } else {
                format!("Reset {} using {:?}.", r.port, r.mode)
            }
        }

        CommandOutput::SerialFlash(r) => {
            if let Some(ref preview) = r.preview {
                let mut out = render_preview(preview);
                let _ = write!(
                    out,
                    "\nfirmware: {} ({} bytes, sha256={})",
                    r.plan.firmware_path.display(),
                    r.plan.firmware_size_bytes,
                    r.plan.firmware_sha256
                );
                out
            } else {
                format!(
                    "Flashed {} to {} via {} (exit={}, {}ms).",
                    r.plan.firmware_path.display(),
                    r.plan.target,
                    r.plan.tool,
                    r.exit_code.unwrap_or(0),
                    r.elapsed_ms.unwrap_or(0)
                )
            }
        }

        CommandOutput::UsbDevices(devices) => {
            if devices.is_empty() {
                return "No USB devices found.".to_string();
            }
            let mut rows = vec![vec![
                "ID".to_string(),
                "BUS:ADDR".to_string(),
                "CLASS".to_string(),
                "PRODUCT".to_string(),
                "VENDOR".to_string(),
            ]];
            for d in devices {
                rows.push(vec![
                    d.id.clone(),
                    format!("{}:{:03}", d.bus_id, d.device_address),
                    d.class_name.clone(),
                    d.product
                        .clone()
                        .or_else(|| d.known_product.clone())
                        .unwrap_or_else(|| "-".to_string()),
                    d.manufacturer
                        .clone()
                        .or_else(|| d.known_vendor.clone())
                        .unwrap_or_else(|| "-".to_string()),
                ]);
            }
            format_table(&rows)
        }

        CommandOutput::UsbDetail(detail) => {
            let d = &detail.device;
            let mut out = format!(
                "ID: {}\nVID:PID: {:04x}:{:04x}\nBus: {} Addr: {:03}\nClass: {} (0x{:02x})\nProduct: {}\nManufacturer: {}\nSerial: {}\n",
                d.id,
                d.vid,
                d.pid,
                d.bus_id,
                d.device_address,
                d.class_name,
                d.device_class,
                d.product.as_deref().or(d.known_product.as_deref()).unwrap_or("-"),
                d.manufacturer.as_deref().or(d.known_vendor.as_deref()).unwrap_or("-"),
                d.serial_number.as_deref().unwrap_or("-")
            );
            for cfg in &detail.configurations {
                let _ = writeln!(
                    out,
                    "Configuration {} (max {} mA):",
                    cfg.configuration_value, cfg.max_power_ma
                );
                for iface in &cfg.interfaces {
                    let _ = writeln!(
                        out,
                        "  Interface {}.{} [0x{:02x} {}]",
                        iface.interface_number, iface.alternate_setting, iface.class, iface.class_name
                    );
                    for ep in &iface.endpoints {
                        let _ = writeln!(
                            out,
                            "    EP 0x{:02x} {} {} max={}B",
                            ep.address, ep.direction, ep.transfer_type, ep.max_packet_size
                        );
                    }
                }
            }
            out.trim_end().to_string()
        }

        CommandOutput::UsbTree(buses) => {
            if buses.is_empty() {
                return "No USB buses found.".to_string();
            }
            let mut out = String::new();
            for bus in buses {
                let _ = writeln!(out, "Bus {} ({} device(s))", bus.bus_id, bus.devices.len());
                for d in &bus.devices {
                    let label = d
                        .product
                        .as_deref()
                        .or(d.known_product.as_deref())
                        .unwrap_or("-");
                    let _ = writeln!(
                        out,
                        "  |-- [{:03}] {}  {:04x}:{:04x}  {} ({})",
                        d.device_address, d.id, d.vid, d.pid, label, d.class_name
                    );
                }
            }
            out.trim_end().to_string()
        }

        CommandOutput::UsbRead(r) => format!(
            "Read {} bytes from {} (if={}, ep=0x{:02x}): 0x{}",
            r.bytes_read, r.target, r.interface, r.endpoint, r.raw_hex
        ),

        CommandOutput::UsbWrite(r) => {
            if let Some(ref preview) = r.preview {
                render_preview(preview)
            } else {
                format!(
                    "Wrote {} bytes to {} (if={}, ep=0x{:02x}).",
                    r.bytes_written, r.target, r.interface, r.endpoint
                )
            }
        }

        CommandOutput::UsbControl(r) => {
            if let Some(ref preview) = r.preview {
                render_preview(preview)
            } else {
                format!(
                    "Control {} transfer on {}: {} bytes{}",
                    r.direction,
                    r.target,
                    r.bytes_transferred,
                    r.data_in_hex
                        .as_deref()
                        .map(|h| format!(" (0x{h})"))
                        .unwrap_or_default()
                )
            }
        }

        CommandOutput::BleAdapters(adapters) => {
            if adapters.is_empty() {
                return "No Bluetooth LE adapters found.".to_string();
            }
            let mut rows = vec![vec![
                "ID".to_string(),
                "NAME".to_string(),
                "POWERED".to_string(),
            ]];
            for a in adapters {
                rows.push(vec![
                    a.id.clone(),
                    a.name.clone(),
                    a.powered
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                ]);
            }
            format_table(&rows)
        }

        CommandOutput::BleDevices(devices) => {
            if devices.is_empty() {
                return "No BLE peripherals found.".to_string();
            }
            let mut rows = vec![vec![
                "ID".to_string(),
                "NAME".to_string(),
                "RSSI".to_string(),
                "SERVICES".to_string(),
            ]];
            for d in devices {
                rows.push(vec![
                    d.id.clone(),
                    d.name.clone().unwrap_or_else(|| "-".to_string()),
                    d.rssi
                        .map(|r| format!("{r} dBm"))
                        .unwrap_or_else(|| "-".to_string()),
                    d.services.len().to_string(),
                ]);
            }
            format_table(&rows)
        }

        CommandOutput::BleDetail(detail) => {
            let mut out = format!(
                "ID: {}\nName: {}\nAddress: {}\n",
                detail.device.id,
                detail.device.name.as_deref().unwrap_or("-"),
                detail.device.address
            );
            for svc in &detail.services {
                let _ = writeln!(
                    out,
                    "Service {} ({})",
                    svc.uuid,
                    svc.name.as_deref().unwrap_or("unknown")
                );
                for ch in &svc.characteristics {
                    let _ = writeln!(
                        out,
                        "  Char {} ({}) [{}]",
                        ch.uuid,
                        ch.name.as_deref().unwrap_or("unknown"),
                        ch.properties.join(",")
                    );
                }
            }
            out.trim_end().to_string()
        }

        CommandOutput::BleRead(r) => format!(
            "{} [{}]: {} (raw=0x{})",
            r.value.name.as_deref().unwrap_or(&r.characteristic),
            r.target,
            r.value.display.as_deref().unwrap_or(&r.value.raw_hex),
            r.value.raw_hex
        ),

        CommandOutput::BleSubscribe(r) => {
            let mut out = format!(
                "Subscribed to {} on {}: {} notification(s) (stopped: {})\n",
                r.characteristic,
                r.target,
                r.notifications.len(),
                r.stopped_reason
            );
            for n in &r.notifications {
                let _ = writeln!(
                    out,
                    "  #{} (+{}ms): {}",
                    n.index,
                    n.elapsed_ms,
                    n.value.display.as_deref().unwrap_or(&n.value.raw_hex)
                );
            }
            out.trim_end().to_string()
        }

        CommandOutput::BleWrite(r) => {
            if let Some(ref preview) = r.preview {
                render_preview(preview)
            } else {
                format!(
                    "Wrote {} bytes to {} on {}.",
                    r.bytes_written, r.characteristic, r.target
                )
            }
        }

        CommandOutput::Printers(printers) => {
            if printers.is_empty() {
                return "No printers found.".to_string();
            }
            let mut rows = vec![vec![
                "ID".to_string(),
                "STATUS".to_string(),
                "DEFAULT".to_string(),
                "DRIVER".to_string(),
                "PORT".to_string(),
            ]];
            for p in printers {
                rows.push(vec![
                    p.id.clone(),
                    p.status.clone(),
                    if p.is_default { "yes" } else { "no" }.to_string(),
                    p.driver.clone().unwrap_or_else(|| "-".to_string()),
                    p.port.clone().unwrap_or_else(|| "-".to_string()),
                ]);
            }
            format_table(&rows)
        }

        CommandOutput::PrinterStatus(s) => format!(
            "Printer: {}\nState: {} (ready={})\nQueued jobs: {}\nDriver: {}\nPort: {}",
            s.name,
            s.state,
            s.ready,
            s.jobs_queued,
            s.driver.as_deref().unwrap_or("-"),
            s.port.as_deref().unwrap_or("-")
        ),

        CommandOutput::PrintJobs(jobs) => {
            if jobs.is_empty() {
                return "No queued print jobs.".to_string();
            }
            let mut rows = vec![vec![
                "JOB".to_string(),
                "DOCUMENT".to_string(),
                "STATUS".to_string(),
                "PAGES".to_string(),
            ]];
            for j in jobs {
                rows.push(vec![
                    j.job_id.to_string(),
                    j.document.clone(),
                    j.status.clone(),
                    format!("{}/{}", j.pages_printed, j.total_pages),
                ]);
            }
            format_table(&rows)
        }

        CommandOutput::Print(r) => {
            if let Some(ref preview) = r.preview {
                let mut out = render_preview(preview);
                if let Some(ref rendered) = r.rendered_preview {
                    let _ = write!(out, "\npreview:\n{rendered}");
                }
                out
            } else {
                format!(
                    "Sent {} bytes ({}) to {} via {}{}.",
                    r.bytes_sent,
                    r.language,
                    r.target,
                    r.transport,
                    r.job_id
                        .map(|id| format!(" (job #{id})"))
                        .unwrap_or_default()
                )
            }
        }

        CommandOutput::CancelJob(r) => {
            if let Some(ref preview) = r.preview {
                render_preview(preview)
            } else {
                format!("Cancelled job #{} on {}.", r.job_id, r.target)
            }
        }
    }
}

fn health_row(name: &str, h: &crate::app::SubsystemHealth) -> Vec<String> {
    vec![
        name.to_string(),
        if h.ok { "ok" } else { "warn" }.to_string(),
        h.count.to_string(),
        h.error
            .clone()
            .or_else(|| h.detail.clone())
            .unwrap_or_else(|| "-".to_string()),
    ]
}

fn render_preview(preview: &ActionPreview) -> String {
    let mut out = format!(
        "[DRY-RUN] {} -> {}\n  {}\n",
        preview.action, preview.target, preview.summary
    );
    if let Some(len) = preview.bytes_len {
        let _ = writeln!(out, "  bytes: {len}");
    }
    if let Some(ref payload) = preview.payload_preview {
        let _ = writeln!(out, "  payload: {payload}");
    }
    if !preview.command_argv.is_empty() {
        let _ = writeln!(out, "  command: {}", preview.command_argv.join(" "));
    }
    for check in &preview.safety_checks {
        let mark = if check.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(out, "  [{mark}] {}: {}", check.name, check.detail);
    }
    let _ = write!(out, "  hint: {}", preview.apply_hint);
    out
}

fn format_table(rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let col_count = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0usize; col_count];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }

    let mut out = String::new();
    for (row_idx, row) in rows.iter().enumerate() {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            if i + 1 < row.len() {
                let pad = widths[i].saturating_sub(cell.chars().count());
                out.push_str(cell);
                for _ in 0..pad {
                    out.push(' ');
                }
            } else {
                out.push_str(cell);
            }
        }
        if row_idx + 1 < rows.len() {
            out.push('\n');
        }
    }
    out
}
