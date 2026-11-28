//! Stdio JSON-RPC 2.0 MCP server (`hwctl mcp`).
//!
//! Exposes read-only and preview-first hardware tools over newline-delimited
//! JSON-RPC on stdin/stdout. Every mutating tool defaults to dry-run preview
//! unless `apply: true` is explicitly passed in tool arguments.

use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::str::FromStr;

use hwctl_ble::BleBackend;
use hwctl_core::device::DeviceKind;
use hwctl_core::envelope::{Envelope, HwError, HwResult};
use hwctl_core::safety::{
    decode_base64_bytes, decode_hex_bytes, DEFAULT_BLE_SUBSCRIBE_TIMEOUT_MS,
    DEFAULT_BLE_TIMEOUT_MS, DEFAULT_FLASH_TIMEOUT_MS, DEFAULT_IO_TIMEOUT_MS,
};
use hwctl_core::sensor::ParseMode;
use hwctl_core::traits::{
    BleReadRequest, BleScanRequest, BleSubscribeRequest, BleWriteRequest, BoardFamily,
    CancelJobRequest, FlashRequest, FlashToolKind, LabelRequest, NewlineMode, PrintRequest,
    PrinterBackend, PrinterLanguage, SerialBackend, SerialQueryRequest, SerialReadRequest,
    SerialResetMode, SerialResetRequest, SerialWriteRequest, UsbBackend, UsbControlRequest,
    UsbReadRequest, UsbWriteRequest,
};
use serde_json::{json, Value};

use crate::app::{AppContext, CommandOutput, ExecutionOutcome};
use crate::cli::{parse_hex_u16, parse_hex_u8};

const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";
/// Maximum JSON-RPC line length accepted on stdin (4 MiB).
const MAX_MCP_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Serve MCP JSON-RPC 2.0 over process stdin/stdout until EOF.
pub async fn run_stdio_server(ctx: &mut AppContext) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_reader_writer(stdin.lock(), stdout.lock(), ctx).await
}

/// Serve MCP JSON-RPC 2.0 over arbitrary `BufRead` / `Write` streams (testable in-process).
pub async fn serve_reader_writer<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    ctx: &mut AppContext,
) -> io::Result<()> {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let limit = (MAX_MCP_LINE_BYTES + 1) as u64;
        let bytes = (&mut reader).take(limit).read_until(b'\n', &mut buf)?;
        if bytes == 0 {
            break;
        }
        if buf.len() > MAX_MCP_LINE_BYTES {
            // Drain remainder of oversized line in bounded zero-allocation chunks
            // so framing stays aligned without risking OOM.
            if !buf.ends_with(b"\n") {
                drain_until_newline(&mut reader)?;
            }
            let err = jsonrpc_error(
                Value::Null,
                -32600,
                "Request exceeds 4 MiB line limit",
            );
            serde_json::to_writer(&mut writer, &err).map_err(io::Error::other)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
            continue;
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(response) = handle_jsonrpc_line(trimmed, ctx).await {
            serde_json::to_writer(&mut writer, &response).map_err(io::Error::other)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// Discard remaining bytes of an oversized line using `fill_buf()`/`consume()`
/// with zero heap allocation until the next newline or EOF.
fn drain_until_newline<R: BufRead>(reader: &mut R) -> io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            reader.consume(pos + 1);
            return Ok(());
        }
        let len = available.len();
        reader.consume(len);
    }
}

/// Process a single JSON-RPC 2.0 request or notification line.
pub async fn handle_jsonrpc_line(line: &str, ctx: &mut AppContext) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(jsonrpc_error(
                Value::Null,
                -32700,
                &format!("Parse error: {e}"),
            ));
        }
    };

    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request"));
    };

    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "Invalid Request: missing method",
        ));
    };
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications have no `id` and expect no JSON-RPC response.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap();

    match method {
        "initialize" => {
            let requested_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let protocol_version = match requested_version {
                "2024-11-05" | "2025-03-26" | "2025-06-18" => requested_version,
                _ => DEFAULT_PROTOCOL_VERSION,
            };
            Some(jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "hwctl",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(id, -32602, "tools/call requires 'name'"));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return Some(jsonrpc_error(
                    id,
                    -32602,
                    "tools/call 'arguments' must be a JSON object",
                ));
            }
            let result = dispatch_tool_call(name, &args, ctx).await;
            Some(jsonrpc_ok(id, result))
        }
        _ => Some(jsonrpc_error(
            id,
            -32601,
            &format!("Method not found: {method}"),
        )),
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

async fn dispatch_tool_call(name: &str, args: &Value, ctx: &mut AppContext) -> Value {
    match execute_tool(name, args, ctx).await {
        Ok(outcome) => {
            let env = if outcome.dry_run {
                Envelope::dry_run(outcome.command, &outcome.output)
            } else {
                Envelope::ok(outcome.command, &outcome.output)
            }
            .with_warnings(outcome.warnings);
            let structured = serde_json::to_value(&env).unwrap_or_else(|_| json!({}));
            let text = serde_json::to_string_pretty(&env).unwrap_or_default();
            json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": structured,
                "isError": false
            })
        }
        Err(err) => {
            let env = Envelope::<()>::error(name, &err);
            let structured = serde_json::to_value(&env).unwrap_or_else(|_| json!({}));
            let text = serde_json::to_string_pretty(&env).unwrap_or_default();
            json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": structured,
                "isError": true
            })
        }
    }
}

async fn execute_tool(name: &str, args: &Value, ctx: &mut AppContext) -> HwResult<ExecutionOutcome> {
    match name {
        "hw_list" => {
            let kind = match opt_str(args, "kind")? {
                Some(k) => Some(DeviceKind::from_str(&k)?),
                None => None,
            };
            ctx.list_devices(kind).await
        }
        "hw_doctor" => ctx.doctor().await,

        // Serial tools
        "serial_list" => Ok(ExecutionOutcome::ok(
            "serial.list",
            CommandOutput::SerialPorts(ctx.serial.list_ports()?),
        )),
        "serial_info" => {
            let target = ctx.resolve_serial_target(&req_str(args, "target")?, false)?;
            Ok(ExecutionOutcome::ok(
                "serial.info",
                CommandOutput::SerialPort(ctx.serial.port_info(&target)?),
            ))
        }
        "serial_read" => {
            let target = ctx.resolve_serial_target(&req_str(args, "target")?, true)?;
            let parse_mode = match opt_str(args, "parse")? {
                Some(p) => ParseMode::from_str(&p)?,
                None => ParseMode::Auto,
            };
            let req = SerialReadRequest {
                port: target,
                baud_rate: opt_u32(args, "baud")?.unwrap_or(115_200),
                max_lines: opt_usize(args, "lines")?,
                max_bytes: opt_usize(args, "bytes")?,
                until_regex: opt_str(args, "until")?,
                parse_mode,
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
            };
            Ok(ExecutionOutcome::ok(
                "serial.read",
                CommandOutput::SerialRead(ctx.serial.read(&req)?),
            ))
        }
        "serial_write" => {
            let target = ctx.resolve_serial_target(&req_str(args, "target")?, true)?;
            let payload = mcp_payload_utf8_hex(args)?;
            let newline = match opt_str(args, "newline")? {
                Some(n) => NewlineMode::from_str(&n)?,
                None => NewlineMode::None,
            };
            let mode = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = SerialWriteRequest {
                port: target,
                baud_rate: opt_u32(args, "baud")?.unwrap_or(115_200),
                payload,
                newline,
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
            };
            let res = ctx.serial.write(&req, mode)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("serial.write", CommandOutput::SerialWrite(res)).with_dry_run(dry))
        }
        "serial_query" => {
            let target = ctx.resolve_serial_target(&req_str(args, "target")?, true)?;
            let send = req_str(args, "send")?.into_bytes();
            let newline = match opt_str(args, "newline")? {
                Some(n) => NewlineMode::from_str(&n)?,
                None => NewlineMode::Lf,
            };
            let parse_mode = match opt_str(args, "parse")? {
                Some(p) => ParseMode::from_str(&p)?,
                None => ParseMode::Auto,
            };
            let mode = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = SerialQueryRequest {
                port: target,
                baud_rate: opt_u32(args, "baud")?.unwrap_or(115_200),
                send,
                newline,
                until_regex: opt_str(args, "until")?,
                max_lines: opt_usize(args, "lines")?,
                max_bytes: opt_usize(args, "bytes")?,
                parse_mode,
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
            };
            let res = ctx.serial.query(&req, mode)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("serial.query", CommandOutput::SerialQuery(res)).with_dry_run(dry))
        }
        "serial_reset" => {
            let target = ctx.resolve_serial_target(&req_str(args, "target")?, true)?;
            let reset_mode = match opt_str(args, "mode")? {
                Some(m) => SerialResetMode::from_str(&m)?,
                None => SerialResetMode::DtrRts,
            };
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = SerialResetRequest {
                port: target,
                mode: reset_mode,
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
            };
            let res = ctx.serial.reset(&req, apply)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("serial.reset", CommandOutput::SerialReset(res)).with_dry_run(dry))
        }
        "serial_flash" => {
            let target = ctx.resolve_serial_target(&req_str(args, "target")?, true)?;
            let firmware_path = PathBuf::from(req_str(args, "firmware")?);
            let board = match opt_str(args, "board")? {
                Some(b) => BoardFamily::from_str(&b)?,
                None => BoardFamily::Auto,
            };
            let tool = match opt_str(args, "tool")? {
                Some(t) => FlashToolKind::from_str(&t)?,
                None => FlashToolKind::Auto,
            };
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = FlashRequest {
                target,
                firmware_path,
                board,
                tool,
                baud_rate: opt_u32(args, "baud")?,
                fqbn: opt_str(args, "fqbn")?,
                chip: opt_str(args, "chip")?,
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_FLASH_TIMEOUT_MS),
            };
            let res = ctx.serial.flash(&req, apply)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("serial.flash", CommandOutput::SerialFlash(res)).with_dry_run(dry))
        }

        // USB tools
        "usb_list" => Ok(ExecutionOutcome::ok(
            "usb.list",
            CommandOutput::UsbDevices(ctx.usb.list_devices()?),
        )),
        "usb_info" => Ok(ExecutionOutcome::ok(
            "usb.info",
            CommandOutput::UsbDetail(ctx.usb.device_info(&req_str(args, "target")?)?),
        )),
        "usb_tree" => Ok(ExecutionOutcome::ok(
            "usb.tree",
            CommandOutput::UsbTree(ctx.usb.device_tree()?),
        )),
        "usb_read" => {
            let req = UsbReadRequest {
                target: req_str(args, "target")?,
                interface: req_u8(args, "interface")?,
                endpoint: req_hex_u8(args, "endpoint")?,
                length: req_usize(args, "len")?,
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
            };
            Ok(ExecutionOutcome::ok(
                "usb.read",
                CommandOutput::UsbRead(ctx.usb.read(&req)?),
            ))
        }
        "usb_write" => {
            let payload = mcp_payload_utf8_hex(args)?;
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = UsbWriteRequest {
                target: req_str(args, "target")?,
                interface: req_u8(args, "interface")?,
                endpoint: req_hex_u8(args, "endpoint")?,
                payload,
                allow_system_device: opt_bool(args, "allow_system_device")?.unwrap_or(false),
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
            };
            let res = ctx.usb.write(&req, apply)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("usb.write", CommandOutput::UsbWrite(res)).with_dry_run(dry))
        }
        "usb_control" => {
            let data_out = match opt_str(args, "hex")? {
                Some(h) => Some(decode_hex_bytes(&h)?),
                None => None,
            };
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = UsbControlRequest {
                target: req_str(args, "target")?,
                request_type: req_hex_u8(args, "request_type")?,
                request: req_hex_u8(args, "request")?,
                value: req_hex_u16(args, "value")?,
                index: req_hex_u16(args, "index")?,
                data_out,
                read_len: opt_usize(args, "len")?,
                allow_system_device: opt_bool(args, "allow_system_device")?.unwrap_or(false),
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
            };
            let res = ctx.usb.control(&req, apply)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("usb.control", CommandOutput::UsbControl(res)).with_dry_run(dry))
        }

        // BLE tools
        "ble_adapters" => Ok(ExecutionOutcome::ok(
            "ble.adapters",
            CommandOutput::BleAdapters(ctx.ble.list_adapters().await?),
        )),
        "ble_scan" => {
            let req = BleScanRequest {
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_IO_TIMEOUT_MS),
                name_filter: opt_str(args, "name")?,
                service_filter: opt_str(args, "service")?,
            };
            Ok(ExecutionOutcome::ok(
                "ble.scan",
                CommandOutput::BleDevices(ctx.ble.scan(&req).await?),
            ))
        }
        "ble_info" => {
            let target = req_str(args, "target")?;
            let timeout_ms = opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_BLE_TIMEOUT_MS);
            Ok(ExecutionOutcome::ok(
                "ble.info",
                CommandOutput::BleDetail(ctx.ble.device_info(&target, timeout_ms).await?),
            ))
        }
        "ble_read" => {
            let req = BleReadRequest {
                target: req_str(args, "target")?,
                characteristic: req_str(args, "characteristic")?,
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_BLE_TIMEOUT_MS),
            };
            Ok(ExecutionOutcome::ok(
                "ble.read",
                CommandOutput::BleRead(ctx.ble.read_characteristic(&req).await?),
            ))
        }
        "ble_subscribe" => {
            let req = BleSubscribeRequest {
                target: req_str(args, "target")?,
                characteristic: req_str(args, "characteristic")?,
                max_count: opt_usize(args, "count")?.unwrap_or(10),
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_BLE_SUBSCRIBE_TIMEOUT_MS),
            };
            Ok(ExecutionOutcome::ok(
                "ble.subscribe",
                CommandOutput::BleSubscribe(ctx.ble.subscribe(&req).await?),
            ))
        }
        "ble_write" => {
            let payload = mcp_payload_ble(args)?;
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = BleWriteRequest {
                target: req_str(args, "target")?,
                characteristic: req_str(args, "characteristic")?,
                payload,
                without_response: opt_bool(args, "without_response")?.unwrap_or(false),
                timeout_ms: opt_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_BLE_TIMEOUT_MS),
            };
            let res = ctx.ble.write_characteristic(&req, apply).await?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("ble.write", CommandOutput::BleWrite(res)).with_dry_run(dry))
        }

        // Printer tools
        "printer_list" => Ok(ExecutionOutcome::ok(
            "printer.list",
            CommandOutput::Printers(ctx.printer.list_printers()?),
        )),
        "printer_status" => {
            let target = ctx.expand_printer_target(&req_str(args, "target")?)?;
            Ok(ExecutionOutcome::ok(
                "printer.status",
                CommandOutput::PrinterStatus(ctx.printer.status(&target)?),
            ))
        }
        "printer_jobs" => {
            let target = ctx.expand_printer_target(&req_str(args, "target")?)?;
            Ok(ExecutionOutcome::ok(
                "printer.jobs",
                CommandOutput::PrintJobs(ctx.printer.jobs(&target)?),
            ))
        }
        "printer_print" => {
            let target = ctx.expand_printer_target(&req_str(args, "target")?)?;
            let payload = match (opt_str(args, "text")?, opt_str(args, "hex")?) {
                (Some(t), None) => t.into_bytes(),
                (None, Some(h)) => decode_hex_bytes(&h)?,
                _ => {
                    return Err(HwError::invalid_input(
                        "printer_print requires exactly one of 'text' or 'hex'",
                    ));
                }
            };
            let language = match opt_str(args, "lang")? {
                Some(l) => PrinterLanguage::from_str(&l)?,
                None => PrinterLanguage::Raw,
            };
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = PrintRequest {
                target,
                language,
                payload,
                document_name: opt_str(args, "document_name")?,
                copies: opt_u32(args, "copies")?.unwrap_or(1),
            };
            let res = ctx.printer.print(&req, apply)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("printer.print", CommandOutput::Print(res)).with_dry_run(dry))
        }
        "printer_label" => {
            let target = ctx.expand_printer_target(&req_str(args, "target")?)?;
            let language = match opt_str(args, "lang")? {
                Some(l) => PrinterLanguage::from_str(&l)?,
                None => PrinterLanguage::Zpl,
            };
            let lines = opt_string_array(args, "lines")?;
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = LabelRequest {
                target,
                language,
                title: opt_str(args, "title")?,
                lines,
                barcode: opt_str(args, "barcode")?,
                qr: opt_str(args, "qr")?,
                width_mm: opt_u32(args, "width_mm")?.unwrap_or(50),
                height_mm: opt_u32(args, "height_mm")?.unwrap_or(30),
                copies: opt_u32(args, "copies")?.unwrap_or(1),
                cut: opt_bool(args, "cut")?.unwrap_or(false),
            };
            let res = ctx.printer.print_label(&req, apply)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("printer.label", CommandOutput::Print(res)).with_dry_run(dry))
        }
        "printer_cancel" => {
            let target = ctx.expand_printer_target(&req_str(args, "target")?)?;
            let apply = AppContext::apply_mode(opt_bool(args, "apply")?);
            let req = CancelJobRequest {
                target,
                job_id: req_u32(args, "job_id")?,
            };
            let res = ctx.printer.cancel_job(&req, apply)?;
            let dry = res.dry_run;
            Ok(ExecutionOutcome::ok("printer.cancel", CommandOutput::CancelJob(res)).with_dry_run(dry))
        }

        unknown => Err(HwError::not_found(format!("unknown MCP tool '{unknown}'"))),
    }
}

fn mcp_payload_utf8_hex(args: &Value) -> HwResult<Vec<u8>> {
    match (opt_str(args, "utf8")?, opt_str(args, "hex")?) {
        (Some(s), None) => Ok(s.into_bytes()),
        (None, Some(h)) => decode_hex_bytes(&h),
        _ => Err(HwError::invalid_input(
            "provide exactly one of 'utf8' or 'hex'",
        )),
    }
}

fn mcp_payload_ble(args: &Value) -> HwResult<Vec<u8>> {
    match (
        opt_str(args, "utf8")?,
        opt_str(args, "hex")?,
        opt_str(args, "base64")?,
    ) {
        (Some(s), None, None) => Ok(s.into_bytes()),
        (None, Some(h), None) => decode_hex_bytes(&h),
        (None, None, Some(b)) => decode_base64_bytes(&b),
        _ => Err(HwError::invalid_input(
            "provide exactly one of 'utf8', 'hex', or 'base64'",
        )),
    }
}

fn req_str(args: &Value, key: &str) -> HwResult<String> {
    opt_str(args, key)?
        .ok_or_else(|| HwError::invalid_input(format!("missing required string argument '{key}'")))
}

fn opt_str(args: &Value, key: &str) -> HwResult<Option<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(HwError::invalid_input(format!(
            "argument '{key}' must be a string"
        ))),
    }
}

fn opt_bool(args: &Value, key: &str) -> HwResult<Option<bool>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(HwError::invalid_input(format!(
            "argument '{key}' must be a boolean"
        ))),
    }
}

fn opt_u64(args: &Value, key: &str) -> HwResult<Option<u64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| HwError::invalid_input(format!("argument '{key}' must be an unsigned integer")))
            .map(Some),
    }
}

fn opt_u32(args: &Value, key: &str) -> HwResult<Option<u32>> {
    opt_u64(args, key)?.map_or(Ok(None), |n| {
        u32::try_from(n)
            .map(Some)
            .map_err(|_| HwError::invalid_input(format!("argument '{key}' out of u32 range")))
    })
}

fn req_u32(args: &Value, key: &str) -> HwResult<u32> {
    opt_u32(args, key)?
        .ok_or_else(|| HwError::invalid_input(format!("missing required integer argument '{key}'")))
}

fn req_u8(args: &Value, key: &str) -> HwResult<u8> {
    let n = opt_u64(args, key)?
        .ok_or_else(|| HwError::invalid_input(format!("missing required integer argument '{key}'")))?;
    u8::try_from(n).map_err(|_| HwError::invalid_input(format!("argument '{key}' out of u8 range")))
}

fn opt_usize(args: &Value, key: &str) -> HwResult<Option<usize>> {
    opt_u64(args, key)?.map_or(Ok(None), |n| {
        usize::try_from(n)
            .map(Some)
            .map_err(|_| HwError::invalid_input(format!("argument '{key}' out of usize range")))
    })
}

fn req_usize(args: &Value, key: &str) -> HwResult<usize> {
    opt_usize(args, key)?
        .ok_or_else(|| HwError::invalid_input(format!("missing required integer argument '{key}'")))
}

fn req_hex_u8(args: &Value, key: &str) -> HwResult<u8> {
    match args.get(key) {
        Some(Value::String(s)) => parse_hex_u8(s).map_err(HwError::invalid_input),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(|| HwError::invalid_input(format!("argument '{key}' out of u8 range"))),
        _ => Err(HwError::invalid_input(format!(
            "missing required hex byte or u8 argument '{key}'"
        ))),
    }
}

fn req_hex_u16(args: &Value, key: &str) -> HwResult<u16> {
    match args.get(key) {
        Some(Value::String(s)) => parse_hex_u16(s).map_err(HwError::invalid_input),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .ok_or_else(|| HwError::invalid_input(format!("argument '{key}' out of u16 range"))),
        _ => Err(HwError::invalid_input(format!(
            "missing required hex u16 argument '{key}'"
        ))),
    }
}

fn opt_string_array(args: &Value, key: &str) -> HwResult<Vec<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| HwError::invalid_input(format!("'{key}' items must be strings")))
            })
            .collect(),
        Some(_) => Err(HwError::invalid_input(format!(
            "argument '{key}' must be an array of strings"
        ))),
    }
}

/// Complete MCP `tools/list` schema catalog.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "hw_list",
            "List connected serial ports, USB devices, BLE adapters, and printers.",
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["serial", "usb", "ble", "printer"] }
                }
            }),
        ),
        tool(
            "hw_doctor",
            "Check serial, USB, BLE adapter, printer queues, installed flashers, and UF2 drives.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "serial_list",
            "List available serial ports with VID/PID board hints.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "serial_info",
            "Inspect metadata for a single serial port.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": { "target": { "type": "string" } }
            }),
        ),
        tool(
            "serial_read",
            "Read bounded sensor or text output from a serial port.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string" },
                    "baud": { "type": "integer", "default": 115200 },
                    "lines": { "type": "integer" },
                    "bytes": { "type": "integer" },
                    "until": { "type": "string" },
                    "parse": { "type": "string", "enum": ["auto", "json", "kv", "csv", "lines", "hex"] },
                    "timeout_ms": { "type": "integer", "default": 5000 }
                }
            }),
        ),
        tool(
            "serial_write",
            "Write UTF-8 or hex payload to a serial port. Dry-run preview by default; pass apply=true to execute.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string" },
                    "utf8": { "type": "string" },
                    "hex": { "type": "string" },
                    "baud": { "type": "integer", "default": 115200 },
                    "newline": { "type": "string", "enum": ["none", "lf", "crlf"] },
                    "timeout_ms": { "type": "integer", "default": 5000 },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "serial_query",
            "Send a serial command and read a bounded response. Dry-run preview by default; pass apply=true to execute.",
            json!({
                "type": "object",
                "required": ["target", "send"],
                "properties": {
                    "target": { "type": "string" },
                    "send": { "type": "string" },
                    "newline": { "type": "string", "enum": ["none", "lf", "crlf"] },
                    "until": { "type": "string" },
                    "lines": { "type": "integer" },
                    "bytes": { "type": "integer" },
                    "parse": { "type": "string", "enum": ["auto", "json", "kv", "csv", "lines", "hex"] },
                    "baud": { "type": "integer", "default": 115200 },
                    "timeout_ms": { "type": "integer", "default": 5000 },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "serial_reset",
            "Reset a board via DTR/RTS pulse or 1200-baud touch. Dry-run preview by default; pass apply=true to execute.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string" },
                    "mode": { "type": "string", "enum": ["dtr-rts", "1200-touch"] },
                    "timeout_ms": { "type": "integer", "default": 5000 },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "serial_flash",
            "Build a flash plan and flash firmware via external tool or UF2 copy. Dry-run preview by default; pass apply=true to execute.",
            json!({
                "type": "object",
                "required": ["target", "firmware"],
                "properties": {
                    "target": { "type": "string" },
                    "firmware": { "type": "string" },
                    "board": { "type": "string", "enum": ["auto", "esp32", "arduino", "rp2040", "stm32", "uf2"] },
                    "tool": { "type": "string", "enum": ["auto", "esptool", "avrdude", "probe-rs", "arduino-cli", "dfu-util", "stm32flash", "bossac", "picotool", "uf2"] },
                    "baud": { "type": "integer" },
                    "fqbn": { "type": "string" },
                    "chip": { "type": "string" },
                    "timeout_ms": { "type": "integer", "default": 120000 },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "usb_list",
            "List connected USB devices with class and vendor/product metadata.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "usb_info",
            "Inspect configurations, interfaces, and endpoints of a USB device.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": { "target": { "type": "string" } }
            }),
        ),
        tool(
            "usb_tree",
            "Show connected USB devices grouped by bus.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "usb_read",
            "Perform a bounded IN transfer from a USB endpoint.",
            json!({
                "type": "object",
                "required": ["target", "interface", "endpoint", "len"],
                "properties": {
                    "target": { "type": "string" },
                    "interface": { "type": "integer" },
                    "endpoint": { "type": "string" },
                    "len": { "type": "integer" },
                    "timeout_ms": { "type": "integer", "default": 5000 }
                }
            }),
        ),
        tool(
            "usb_write",
            "Write bytes to a USB endpoint (blocks HID/Hub/Audio/Network by default). Dry-run preview unless apply=true.",
            json!({
                "type": "object",
                "required": ["target", "interface", "endpoint"],
                "properties": {
                    "target": { "type": "string" },
                    "interface": { "type": "integer" },
                    "endpoint": { "type": "string" },
                    "hex": { "type": "string" },
                    "utf8": { "type": "string" },
                    "allow_system_device": { "type": "boolean", "default": false },
                    "timeout_ms": { "type": "integer", "default": 5000 },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "usb_control",
            "Send a USB control transfer (blocks HID/Hub/Audio/Network by default). Dry-run preview unless apply=true.",
            json!({
                "type": "object",
                "required": ["target", "request_type", "request", "value", "index"],
                "properties": {
                    "target": { "type": "string" },
                    "request_type": { "type": "string" },
                    "request": { "type": "string" },
                    "value": { "type": "string" },
                    "index": { "type": "string" },
                    "len": { "type": "integer" },
                    "hex": { "type": "string" },
                    "allow_system_device": { "type": "boolean", "default": false },
                    "timeout_ms": { "type": "integer", "default": 5000 },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "ble_adapters",
            "List local Bluetooth LE adapters.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "ble_scan",
            "Scan for nearby BLE peripherals for a bounded duration.",
            json!({
                "type": "object",
                "properties": {
                    "timeout_ms": { "type": "integer", "default": 5000 },
                    "name": { "type": "string" },
                    "service": { "type": "string" }
                }
            }),
        ),
        tool(
            "ble_info",
            "Inspect GATT services and characteristics of a BLE peripheral.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string" },
                    "timeout_ms": { "type": "integer", "default": 8000 }
                }
            }),
        ),
        tool(
            "ble_read",
            "Read and decode a BLE GATT characteristic (UUID or alias such as battery, temperature, humidity).",
            json!({
                "type": "object",
                "required": ["target", "characteristic"],
                "properties": {
                    "target": { "type": "string" },
                    "characteristic": { "type": "string" },
                    "timeout_ms": { "type": "integer", "default": 8000 }
                }
            }),
        ),
        tool(
            "ble_subscribe",
            "Collect bounded notifications from a BLE GATT characteristic.",
            json!({
                "type": "object",
                "required": ["target", "characteristic"],
                "properties": {
                    "target": { "type": "string" },
                    "characteristic": { "type": "string" },
                    "count": { "type": "integer", "default": 10 },
                    "timeout_ms": { "type": "integer", "default": 10000 }
                }
            }),
        ),
        tool(
            "ble_write",
            "Write UTF-8, hex, or base64 data to a BLE GATT characteristic. Dry-run preview unless apply=true.",
            json!({
                "type": "object",
                "required": ["target", "characteristic"],
                "properties": {
                    "target": { "type": "string" },
                    "characteristic": { "type": "string" },
                    "utf8": { "type": "string" },
                    "hex": { "type": "string" },
                    "base64": { "type": "string" },
                    "without_response": { "type": "boolean", "default": false },
                    "timeout_ms": { "type": "integer", "default": 8000 },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "printer_list",
            "List installed OS print queues.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "printer_status",
            "Inspect status for an OS printer, tcp://host:port, or file://path target.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": { "target": { "type": "string" } }
            }),
        ),
        tool(
            "printer_jobs",
            "List queued print jobs for an OS printer.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": { "target": { "type": "string" } }
            }),
        ),
        tool(
            "printer_print",
            "Send raw, text, ZPL, TSPL, or ESC/POS data to a printer target. Dry-run preview unless apply=true.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string" },
                    "text": { "type": "string" },
                    "hex": { "type": "string" },
                    "lang": { "type": "string", "enum": ["raw", "text", "zpl", "tspl", "escpos"] },
                    "copies": { "type": "integer", "default": 1 },
                    "document_name": { "type": "string" },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "printer_label",
            "Compose and send a ZPL, TSPL, ESC/POS, or plain-text label. Dry-run preview unless apply=true.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string" },
                    "lang": { "type": "string", "enum": ["zpl", "tspl", "escpos", "text"] },
                    "title": { "type": "string" },
                    "lines": { "type": "array", "items": { "type": "string" } },
                    "barcode": { "type": "string" },
                    "qr": { "type": "string" },
                    "width_mm": { "type": "integer", "default": 50 },
                    "height_mm": { "type": "integer", "default": 30 },
                    "copies": { "type": "integer", "default": 1 },
                    "cut": { "type": "boolean", "default": false },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool(
            "printer_cancel",
            "Cancel a queued print job on an OS printer. Dry-run preview unless apply=true.",
            json!({
                "type": "object",
                "required": ["target", "job_id"],
                "properties": {
                    "target": { "type": "string" },
                    "job_id": { "type": "integer" },
                    "apply": { "type": "boolean", "default": false }
                }
            }),
        ),
    ]
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema
    })
}
