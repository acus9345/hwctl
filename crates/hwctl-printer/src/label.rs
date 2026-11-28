//! Label composer for ZPL II, TSPL/TSPL2, ESC/POS, and plain text.
//!
//! Converts a [`LabelRequest`] into printer-ready bytes along with a concise
//! human-readable preview suitable for dry-run inspection by agents and users.

use std::fmt::Write as _;

use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::safety::format_payload_preview;
use hwctl_core::traits::{LabelRequest, PrinterLanguage};

/// Standard thermal label printer resolution (203 DPI ≈ 8 dots/mm).
pub const DEFAULT_DOTS_PER_MM: u32 = 8;
/// Maximum allowed label dimension in millimeters.
pub const MAX_LABEL_DIMENSION_MM: u32 = 500;
/// Maximum allowed copy count per print request.
pub const MAX_COPIES: u32 = 1_000;
/// Maximum allowed composed label payload size (64 MiB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// Rendered output produced by [`compose_label`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedLabel {
    /// Raw command bytes ready to send to the target transport or spooler.
    pub bytes: Vec<u8>,
    /// Human-readable preview of the label content and geometry.
    pub human_preview: String,
    /// Concise preview of the wire payload (text for ZPL/TSPL/Text, hex for ESC/POS).
    pub payload_preview: String,
}

/// Validate and render a [`LabelRequest`] into target printer commands and previews.
pub fn compose_label(req: &LabelRequest) -> HwResult<RenderedLabel> {
    validate_label_request(req)?;

    let bytes = match req.language {
        PrinterLanguage::Zpl => compose_zpl(req)?,
        PrinterLanguage::Tspl => compose_tspl(req)?,
        PrinterLanguage::EscPos => compose_escpos(req)?,
        PrinterLanguage::Text => compose_text(req)?,
        PrinterLanguage::Raw => {
            return Err(HwError::invalid_input_with_hint(
                "label composer does not support language 'raw'",
                "Choose one of: zpl, tspl, escpos, text (or use `printer print --lang raw` for raw bytes).",
            ));
        }
    };

    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(HwError::invalid_input_with_hint(
            format!(
                "composed label payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
                bytes.len()
            ),
            "Reduce label content or copy count.",
        ));
    }

    let human_preview = build_human_preview(req, &bytes);
    let payload_preview = format_payload_preview(&bytes, 256);

    Ok(RenderedLabel {
        bytes,
        human_preview,
        payload_preview,
    })
}

/// Validate geometry, copy count, and content fields of a [`LabelRequest`].
pub fn validate_label_request(req: &LabelRequest) -> HwResult<()> {
    if req.width_mm == 0 || req.width_mm > MAX_LABEL_DIMENSION_MM {
        return Err(HwError::invalid_input_with_hint(
            format!("label width_mm ({}) is out of range", req.width_mm),
            format!("Pass width_mm between 1 and {MAX_LABEL_DIMENSION_MM}."),
        ));
    }
    if req.height_mm == 0 || req.height_mm > MAX_LABEL_DIMENSION_MM {
        return Err(HwError::invalid_input_with_hint(
            format!("label height_mm ({}) is out of range", req.height_mm),
            format!("Pass height_mm between 1 and {MAX_LABEL_DIMENSION_MM}."),
        ));
    }
    if req.copies == 0 || req.copies > MAX_COPIES {
        return Err(HwError::invalid_input_with_hint(
            format!("copies ({}) is out of range", req.copies),
            format!("Pass copies between 1 and {MAX_COPIES}."),
        ));
    }

    let has_title = req.title.as_deref().is_some_and(|s| !s.trim().is_empty());
    let has_lines = req.lines.iter().any(|l| !l.trim().is_empty());
    let has_barcode = req.barcode.as_deref().is_some_and(|s| !s.trim().is_empty());
    let has_qr = req.qr.as_deref().is_some_and(|s| !s.trim().is_empty());

    if !(has_title || has_lines || has_barcode || has_qr) {
        return Err(HwError::invalid_input_with_hint(
            "label has no content to render",
            "Provide at least one of: --title, --text, --barcode, or --qr.",
        ));
    }

    if let Some(barcode) = req.barcode.as_deref() {
        validate_code128(barcode)?;
    }

    if let Some(qr) = req.qr.as_deref() {
        if qr.trim().is_empty() {
            return Err(HwError::invalid_input_with_hint(
                "QR payload cannot be empty",
                "Omit --qr or provide non-empty content.",
            ));
        }
    }

    Ok(())
}

/// Validate Code128 subset B barcode payload (printable ASCII 0x20..=0x7E, non-empty, <= 128 chars).
fn validate_code128(data: &str) -> HwResult<()> {
    if data.is_empty() {
        return Err(HwError::invalid_input("barcode value cannot be empty"));
    }
    if data.len() > 128 {
        return Err(HwError::invalid_input_with_hint(
            format!("barcode value is too long ({} bytes, max 128)", data.len()),
            "Use a shorter Code128 value or encode longer payloads as a QR code.",
        ));
    }
    if !data.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return Err(HwError::invalid_input_with_hint(
            "Code128 barcode must contain only printable ASCII characters (0x20..=0x7E)",
            "Remove control or non-ASCII characters from --barcode, or use --qr for UTF-8 data.",
        ));
    }
    Ok(())
}

/// Strip control characters (`\r`, `\n`, `\0`, ESC, etc.) into spaces so single-line
/// text fields cannot inject raw printer commands.
fn sanitize_single_line(input: &str) -> String {
    input
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Escape ZPL command prefix characters (`^`, `~`, `\`) for `^FH\` hex mode.
/// Returns `Some(escaped)` if escaping was needed, or `None` if `clean` is already safe.
fn zpl_hex_escape(clean: &str) -> Option<String> {
    if !clean.chars().any(|c| matches!(c, '^' | '~' | '\\')) {
        return None;
    }
    let mut escaped = String::with_capacity(clean.len() + 16);
    for ch in clean.chars() {
        match ch {
            '^' => escaped.push_str("\\5E"),
            '~' => escaped.push_str("\\7E"),
            '\\' => escaped.push_str("\\5C"),
            other => escaped.push(other),
        }
    }
    Some(escaped)
}

/// Format a ZPL II `^FD...^FS` payload safely (with optional prefix such as `QA,` for QR).
///
/// If the text contains ZPL command prefix characters (`^`, `~`, `\`), emits
/// `^FH\` and hex-encodes those characters to prevent command injection.
fn zpl_field_data_with_prefix(prefix: &str, input: &str) -> String {
    let clean = sanitize_single_line(input);
    match zpl_hex_escape(&clean) {
        Some(escaped) => format!("^FH\\^FD{prefix}{escaped}^FS"),
        None => format!("^FD{prefix}{clean}^FS"),
    }
}

fn zpl_field_data(input: &str) -> String {
    zpl_field_data_with_prefix("", input)
}

/// Escape ZPL `^BC` Code 128 invocation character (`>` -> `>0`) before applying
/// standard ZPL command-prefix hex escaping (`^`, `~`, `\`).
fn zpl_code128_field_data(barcode: &str) -> String {
    let clean = sanitize_single_line(barcode);
    let escaped_gt = clean.replace('>', ">0");
    match zpl_hex_escape(&escaped_gt) {
        Some(escaped) => format!("^FH\\^FD{escaped}^FS"),
        None => format!("^FD{escaped_gt}^FS"),
    }
}

/// Escape ESC/POS `GS k 73` Code 128 control character (`{` -> `{{`).
fn escpos_code128_escape(barcode: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(barcode.len() + 4);
    for &b in barcode.as_bytes() {
        if b == b'{' {
            out.push(b'{');
            out.push(b'{');
        } else {
            out.push(b);
        }
    }
    out
}

/// Escape text for TSPL quoted string literals (`"..."`).
fn tspl_escape(input: &str) -> String {
    let clean = sanitize_single_line(input);
    let mut out = String::with_capacity(clean.len() + 8);
    for ch in clean.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

/// Compose a ZPL II label program at 203 DPI (8 dots/mm).
fn compose_zpl(req: &LabelRequest) -> HwResult<Vec<u8>> {
    let width_dots = req.width_mm.saturating_mul(DEFAULT_DOTS_PER_MM);
    let height_dots = req.height_mm.saturating_mul(DEFAULT_DOTS_PER_MM);
    let margin_x = 16u32;
    let mut cursor_y = 16u32;

    let mut zpl = String::with_capacity(512);
    zpl.push_str("^XA\n");
    zpl.push_str("^CI28\n");
    let _ = writeln!(zpl, "^PW{width_dots}");
    let _ = writeln!(zpl, "^LL{height_dots}");
    if req.cut {
        zpl.push_str("^MMC\n");
    }

    if let Some(title) = req.title.as_deref().filter(|s| !s.is_empty()) {
        let fd = zpl_field_data(title);
        let _ = writeln!(zpl, "^FO{margin_x},{cursor_y}^A0N,36,36{fd}");
        cursor_y = cursor_y.saturating_add(44);
    }

    for line in &req.lines {
        let fd = zpl_field_data(line);
        let _ = writeln!(zpl, "^FO{margin_x},{cursor_y}^A0N,24,24{fd}");
        cursor_y = cursor_y.saturating_add(30);
    }

    if let Some(barcode) = req.barcode.as_deref() {
        let fd = zpl_code128_field_data(barcode);
        let _ = writeln!(zpl, "^FO{margin_x},{cursor_y}^BY2,2,50^BCN,50,Y,N,N{fd}");
        cursor_y = cursor_y.saturating_add(82);
    }

    if let Some(qr) = req.qr.as_deref() {
        let fd = zpl_field_data_with_prefix("QA,", qr);
        let _ = writeln!(zpl, "^FO{margin_x},{cursor_y}^BQN,2,4{fd}");
    }

    let _ = writeln!(zpl, "^PQ{},0,1,Y", req.copies);
    zpl.push_str("^XZ\n");

    Ok(zpl.into_bytes())
}

/// Compose a TSPL/TSPL2 label program at 203 DPI (8 dots/mm).
fn compose_tspl(req: &LabelRequest) -> HwResult<Vec<u8>> {
    let margin_x = 16u32;
    let mut cursor_y = 16u32;

    let mut tspl = String::with_capacity(512);
    let _ = write!(tspl, "SIZE {} mm, {} mm\r\n", req.width_mm, req.height_mm);
    tspl.push_str("GAP 2 mm, 0 mm\r\n");
    tspl.push_str("DIRECTION 1\r\n");
    tspl.push_str("CLS\r\n");
    if req.cut {
        tspl.push_str("SET CUTTER 1\r\n");
    }

    if let Some(title) = req.title.as_deref().filter(|s| !s.is_empty()) {
        let escaped = tspl_escape(title);
        let _ = write!(tspl, "TEXT {margin_x},{cursor_y},\"3\",0,1,1,\"{escaped}\"\r\n");
        cursor_y = cursor_y.saturating_add(36);
    }

    for line in &req.lines {
        let escaped = tspl_escape(line);
        let _ = write!(tspl, "TEXT {margin_x},{cursor_y},\"2\",0,1,1,\"{escaped}\"\r\n");
        cursor_y = cursor_y.saturating_add(28);
    }

    if let Some(barcode) = req.barcode.as_deref() {
        let escaped = tspl_escape(barcode);
        let _ = write!(
            tspl,
            "BARCODE {margin_x},{cursor_y},\"128\",56,1,0,2,2,\"{escaped}\"\r\n"
        );
        cursor_y = cursor_y.saturating_add(84);
    }

    if let Some(qr) = req.qr.as_deref() {
        let escaped = tspl_escape(qr);
        let _ = write!(
            tspl,
            "QRCODE {margin_x},{cursor_y},M,4,A,0,\"{escaped}\"\r\n"
        );
    }

    let _ = write!(tspl, "PRINT {},1\r\n", req.copies);

    Ok(tspl.into_bytes())
}

/// Compose an ESC/POS thermal receipt/label byte stream.
fn compose_escpos(req: &LabelRequest) -> HwResult<Vec<u8>> {
    if let Some(qr) = req.qr.as_deref() {
        // ESC/POS GS ( k uses a 16-bit parameter length: data.len() + 3 <= u16::MAX.
        if qr.len() > 7_089 {
            return Err(HwError::invalid_input_with_hint(
                format!("QR payload is too large for ESC/POS ({} bytes)", qr.len()),
                "Keep QR payloads under 2048 bytes for reliable thermal printing.",
            ));
        }
    }

    let mut single = Vec::with_capacity(256);

    // ESC @ — Initialize printer
    single.extend_from_slice(&[0x1B, 0x40]);

    if let Some(title) = req.title.as_deref().filter(|s| !s.is_empty()) {
        // Bold ON + double height/width
        single.extend_from_slice(&[0x1B, 0x45, 0x01]);
        single.extend_from_slice(&[0x1D, 0x21, 0x11]);
        single.extend_from_slice(sanitize_single_line(title).as_bytes());
        single.push(b'\n');
        // Normal size + Bold OFF
        single.extend_from_slice(&[0x1D, 0x21, 0x00]);
        single.extend_from_slice(&[0x1B, 0x45, 0x00]);
    }

    for line in &req.lines {
        single.extend_from_slice(sanitize_single_line(line).as_bytes());
        single.push(b'\n');
    }

    if let Some(barcode) = req.barcode.as_deref() {
        // Barcode height = 60 dots, module width = 2, HRI below barcode
        single.extend_from_slice(&[0x1D, 0x68, 60]);
        single.extend_from_slice(&[0x1D, 0x77, 2]);
        single.extend_from_slice(&[0x1D, 0x48, 2]);
        // GS k 73 <n> {B <data> (Code128 Subset B; escape literal '{' as '{{')
        let data_bytes = escpos_code128_escape(barcode);
        let total_len = u8::try_from(data_bytes.len() + 2).map_err(|_| {
            HwError::invalid_input("ESC/POS Code128 barcode exceeds maximum 253 bytes after escaping")
        })?;
        single.extend_from_slice(&[0x1D, 0x6B, 73, total_len, b'{', b'B']);
        single.extend_from_slice(&data_bytes);
        single.push(b'\n');
    }

    if let Some(qr) = req.qr.as_deref() {
        let qr_clean = sanitize_single_line(qr);
        let qr_bytes = qr_clean.as_bytes();
        let store_len = u16::try_from(qr_bytes.len() + 3)
            .map_err(|_| HwError::invalid_input("ESC/POS QR payload too large"))?;
        let [p_l, p_h] = store_len.to_le_bytes();

        // Model 2
        single.extend_from_slice(&[0x1D, 0x28, 0x6B, 0x04, 0x00, 0x31, 0x41, 0x32, 0x00]);
        // Module size 5
        single.extend_from_slice(&[0x1D, 0x28, 0x6B, 0x03, 0x00, 0x31, 0x43, 0x05]);
        // Error correction level M (0x31)
        single.extend_from_slice(&[0x1D, 0x28, 0x6B, 0x03, 0x00, 0x31, 0x45, 0x31]);
        // Store symbol data
        single.extend_from_slice(&[0x1D, 0x28, 0x6B, p_l, p_h, 0x31, 0x50, 0x30]);
        single.extend_from_slice(qr_bytes);
        // Print symbol
        single.extend_from_slice(&[0x1D, 0x28, 0x6B, 0x03, 0x00, 0x31, 0x51, 0x30]);
        single.push(b'\n');
    }

    // Feed 3 lines
    single.extend_from_slice(&[0x1B, 0x64, 0x03]);

    if req.cut {
        // GS V 66 0 — Feed and partial cut
        single.extend_from_slice(&[0x1D, 0x56, 0x42, 0x00]);
    }

    if req.copies == 1 {
        return Ok(single);
    }

    let total = single
        .len()
        .checked_mul(req.copies as usize)
        .filter(|&n| n <= MAX_PAYLOAD_BYTES)
        .ok_or_else(|| {
            HwError::invalid_input_with_hint(
                format!(
                    "expanded ESC/POS label payload exceeds limit ({MAX_PAYLOAD_BYTES} bytes)"
                ),
                "Reduce label content or copy count.",
            )
        })?;
    let mut out = Vec::with_capacity(total);
    for _ in 0..req.copies {
        out.extend_from_slice(&single);
    }
    Ok(out)
}

/// Compose a plain-text label suitable for generic text printers or inspection.
fn compose_text(req: &LabelRequest) -> HwResult<Vec<u8>> {
    let cols = (req.width_mm as usize / 2).clamp(20, 64);
    let rule = "=".repeat(cols);
    let mut single = String::with_capacity(256);

    if let Some(title) = req.title.as_deref().filter(|s| !s.is_empty()) {
        let _ = writeln!(single, "{}", sanitize_single_line(title));
        let _ = writeln!(single, "{rule}");
    }
    for line in &req.lines {
        let _ = writeln!(single, "{}", sanitize_single_line(line));
    }
    if let Some(barcode) = req.barcode.as_deref() {
        let _ = writeln!(single, "[CODE128: {}]", sanitize_single_line(barcode));
    }
    if let Some(qr) = req.qr.as_deref() {
        let _ = writeln!(single, "[QR: {}]", sanitize_single_line(qr));
    }
    if req.cut {
        let _ = writeln!(single, "--- CUT ---");
    }

    if req.copies == 1 {
        return Ok(single.into_bytes());
    }

    let sep_bytes = (req.copies as usize).saturating_sub(1);
    let total = single
        .len()
        .checked_mul(req.copies as usize)
        .and_then(|n| n.checked_add(sep_bytes))
        .filter(|&n| n <= MAX_PAYLOAD_BYTES)
        .ok_or_else(|| {
            HwError::invalid_input_with_hint(
                format!("expanded text label payload exceeds limit ({MAX_PAYLOAD_BYTES} bytes)"),
                "Reduce label content or copy count.",
            )
        })?;
    let mut out = String::with_capacity(total);
    for idx in 0..req.copies {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&single);
    }
    Ok(out.into_bytes())
}

/// Build a concise human-readable preview summarizing the label layout and command output.
fn build_human_preview(req: &LabelRequest, bytes: &[u8]) -> String {
    let mut out = String::with_capacity(256);
    let _ = writeln!(
        out,
        "Label ({} | {}x{}mm | copies={} | cut={} | {} bytes)",
        req.language,
        req.width_mm,
        req.height_mm,
        req.copies,
        req.cut,
        bytes.len()
    );
    if let Some(title) = req.title.as_deref().filter(|s| !s.is_empty()) {
        let _ = writeln!(out, "  Title:   {}", sanitize_single_line(title));
    }
    for line in &req.lines {
        let _ = writeln!(out, "  Text:    {}", sanitize_single_line(line));
    }
    if let Some(barcode) = req.barcode.as_deref() {
        let _ = writeln!(out, "  Code128: {}", sanitize_single_line(barcode));
    }
    if let Some(qr) = req.qr.as_deref() {
        let _ = writeln!(out, "  QR:      {}", sanitize_single_line(qr));
    }

    match req.language {
        PrinterLanguage::Zpl | PrinterLanguage::Tspl | PrinterLanguage::Text => {
            if let Ok(text) = std::str::from_utf8(bytes) {
                out.push_str("---\n");
                out.push_str(text.trim_end());
            }
        }
        PrinterLanguage::EscPos | PrinterLanguage::Raw => {
            out.push_str("---\n");
            out.push_str(&format_payload_preview(bytes, 128));
        }
    }

    out
}
