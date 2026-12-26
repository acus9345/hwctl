//! Preview-first apply gate, USB class guardrails, timeout validation,
//! and payload encoding/decoding helpers.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::envelope::{HwError, HwResult};

/// Default timeout for serial/USB blocking I/O operations (5s).
pub const DEFAULT_IO_TIMEOUT_MS: u64 = 5_000;
/// Default timeout for BLE connect/info/read operations (8s).
pub const DEFAULT_BLE_TIMEOUT_MS: u64 = 8_000;
/// Default timeout for BLE notification subscriptions (10s).
pub const DEFAULT_BLE_SUBSCRIBE_TIMEOUT_MS: u64 = 10_000;
/// Default timeout for board flashing commands (120s).
pub const DEFAULT_FLASH_TIMEOUT_MS: u64 = 120_000;
/// Upper bound for any single operation timeout (10 minutes).
pub const MAX_TIMEOUT_MS: u64 = 600_000;

/// Execution mode for mutating hardware operations.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApplyMode {
    /// Preview only; do not send bytes, flash firmware, or print physically.
    #[default]
    DryRun,
    /// Execute the operation against the target device/transport.
    Apply,
}

impl ApplyMode {
    /// Derive `ApplyMode` from CLI flags `--apply` and `--confirm` (alias).
    pub fn from_flags(apply: bool, confirm: bool) -> Self {
        if apply || confirm {
            Self::Apply
        } else {
            Self::DryRun
        }
    }

    pub fn is_apply(self) -> bool {
        matches!(self, Self::Apply)
    }

    pub fn is_dry_run(self) -> bool {
        matches!(self, Self::DryRun)
    }

    /// Return `Err(HwError::ApplyRequired)` when in `DryRun` mode.
    pub fn require_apply(self, action: &str) -> HwResult<()> {
        if self.is_apply() {
            Ok(())
        } else {
            Err(HwError::apply_required(action))
        }
    }
}

/// Individual safety check evaluated prior to executing a mutating action.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SafetyCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

impl SafetyCheck {
    pub fn pass(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            passed: true,
            detail: detail.into(),
        }
    }

    pub fn fail(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            passed: false,
            detail: detail.into(),
        }
    }
}

/// Structured preview returned in `Envelope.data` whenever a mutating command
/// runs in `ApplyMode::DryRun`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActionPreview {
    pub action: String,
    pub target: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_len: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub safety_checks: Vec<SafetyCheck>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, serde_json::Value>,
    pub apply_hint: String,
}

impl ActionPreview {
    pub fn new(
        action: impl Into<String>,
        target: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        let action = action.into();
        let apply_hint = format!("Re-run with --apply to execute '{action}'.");
        Self {
            action,
            target: target.into(),
            summary: summary.into(),
            bytes_len: None,
            payload_preview: None,
            command_argv: Vec::new(),
            safety_checks: Vec::new(),
            details: BTreeMap::new(),
            apply_hint,
        }
    }

    pub fn with_bytes_len(mut self, len: usize) -> Self {
        self.bytes_len = Some(len);
        self
    }

    pub fn with_payload_preview(mut self, preview: impl Into<String>) -> Self {
        self.payload_preview = Some(preview.into());
        self
    }

    pub fn with_command_argv(mut self, argv: Vec<String>) -> Self {
        self.command_argv = argv;
        self
    }

    pub fn with_check(mut self, check: SafetyCheck) -> Self {
        self.safety_checks.push(check);
        self
    }

    pub fn with_detail(mut self, key: impl Into<String>, value: serde_json::Value) -> Self {
        self.details.insert(key.into(), value);
        self
    }

    pub fn with_apply_hint(mut self, hint: impl Into<String>) -> Self {
        self.apply_hint = hint.into();
        self
    }
}

/// USB class/subclass/protocol tuple from device or interface descriptors.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbClassDescriptor {
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

impl UsbClassDescriptor {
    pub const fn new(class: u8, subclass: u8, protocol: u8) -> Self {
        Self {
            class,
            subclass,
            protocol,
        }
    }
}

/// Human-readable USB-IF base class name.
pub fn usb_class_name(class: u8) -> &'static str {
    match class {
        0x00 => "Defined at Interface",
        0x01 => "Audio",
        0x02 => "Communications (CDC)",
        0x03 => "HID (Human Interface Device)",
        0x05 => "Physical",
        0x06 => "Image",
        0x07 => "Printer",
        0x08 => "Mass Storage",
        0x09 => "Hub",
        0x0A => "CDC-Data",
        0x0B => "Smart Card",
        0x0D => "Content Security",
        0x0E => "Video",
        0x0F => "Personal Healthcare",
        0x10 => "Audio/Video",
        0x11 => "Billboard",
        0xDC => "Diagnostic",
        0xE0 => "Wireless Controller",
        0xEF => "Miscellaneous",
        0xFE => "Application Specific",
        0xFF => "Vendor Specific",
        _ => "Unknown",
    }
}

/// Protected tunnel/proxy adapter substrings enforced unconditionally (ADR-006).
pub const PROTECTED_TUNNEL_KEYWORDS: &[&str] = &["sing-box", "singbox", "wintun", "tap-windows"];

/// Network adapter descriptive keywords blocked by default unless `--allow-system-device` is set.
pub const BLOCKED_NETWORK_KEYWORDS: &[&str] = &[
    "ethernet",
    "rndis",
    "wi-fi",
    "wifi",
    "wlan",
    "network adapter",
    "lan adapter",
];

/// Unconditionally reject any device whose descriptive strings match protected
/// tunnel/proxy keywords (ADR-006). Applies to both reads and writes.
pub fn check_protected_tunnel_names(device_label: &str, names: &[&str]) -> HwResult<()> {
    for name in names {
        let lower = name.to_ascii_lowercase();
        for forbidden in PROTECTED_TUNNEL_KEYWORDS {
            if lower.contains(forbidden) {
                return Err(HwError::device_blocked(
                    device_label,
                    format!("protected tunnel/network adapter '{name}' cannot be modified"),
                    Some(
                        "Tunnel and proxy adapters are permanently protected by safety policy (ADR-006)."
                            .to_string(),
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Guardrail policy for raw USB writes and control transfers.
///
/// By default blocks HID input devices (keyboards/mice), USB hubs, audio devices,
/// network/wireless adapters, and interface-defined (`0x00`) devices with no
/// enumerated interfaces unless `allow_system_device` is set.
/// Protected tunnel/proxy adapters (e.g. `sing-box`, `wintun`, `tap-windows`) are
/// unconditionally blocked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsbSafetyPolicy {
    pub allow_system_device: bool,
}

impl UsbSafetyPolicy {
    pub const fn new(allow_system_device: bool) -> Self {
        Self {
            allow_system_device,
        }
    }

    /// Check a single USB class tuple (`class`, optional `subclass`, optional `protocol`).
    pub fn check_class(
        &self,
        device_label: &str,
        class: u8,
        subclass: Option<u8>,
        protocol: Option<u8>,
    ) -> HwResult<()> {
        if self.allow_system_device {
            return Ok(());
        }

        if let Some(reason) = blocked_usb_class_reason(class, subclass, protocol) {
            return Err(HwError::device_blocked(
                device_label,
                reason,
                Some("Pass --allow-system-device only if you intentionally want raw USB access to this system class.".to_string()),
            ));
        }

        Ok(())
    }

    /// Check descriptive strings against [`BLOCKED_NETWORK_KEYWORDS`] unless
    /// `allow_system_device` is set.
    pub fn check_network_adapter_names(&self, device_label: &str, names: &[&str]) -> HwResult<()> {
        if self.allow_system_device {
            return Ok(());
        }
        for name in names {
            let lower = name.to_ascii_lowercase();
            for keyword in BLOCKED_NETWORK_KEYWORDS {
                if lower.contains(keyword) {
                    return Err(HwError::device_blocked(
                        device_label,
                        format!("network adapter '{name}' is blocked by default"),
                        Some("Pass --allow-system-device only if you intentionally want raw USB access to a network device.".to_string()),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Validate a USB device descriptor, all its interface descriptors, and optional
    /// product/manufacturer strings before raw writes or control transfers.
    pub fn check_device(
        &self,
        device_label: &str,
        device_desc: UsbClassDescriptor,
        interfaces: &[UsbClassDescriptor],
        product_name: Option<&str>,
    ) -> HwResult<()> {
        // Unconditional protection for tunnel/proxy adapters (ADR-006).
        if let Some(name) = product_name {
            check_protected_tunnel_names(device_label, &[name])?;
        }

        if self.allow_system_device {
            return Ok(());
        }

        if device_desc.class == 0x00 && interfaces.is_empty() {
            return Err(HwError::device_blocked(
                device_label,
                "USB device uses interface-defined class (0x00) but no interface descriptors were enumerated (fail-closed)",
                Some("Pass --allow-system-device only if you verified this device is not a HID, hub, audio, or network device.".to_string()),
            ));
        }

        if device_desc.class != 0x00 {
            self.check_class(
                device_label,
                device_desc.class,
                Some(device_desc.subclass),
                Some(device_desc.protocol),
            )?;
        }

        for iface in interfaces {
            self.check_class(
                device_label,
                iface.class,
                Some(iface.subclass),
                Some(iface.protocol),
            )?;
        }

        if let Some(name) = product_name {
            self.check_network_adapter_names(device_label, &[name])?;
        }

        Ok(())
    }
}

fn blocked_usb_class_reason(
    class: u8,
    subclass: Option<u8>,
    protocol: Option<u8>,
) -> Option<&'static str> {
    match class {
        0x01 => Some("USB Audio class (0x01) is blocked by default"),
        0x03 => Some("USB HID class (0x03 — keyboards/mice/input) is blocked by default"),
        0x09 => Some("USB Hub class (0x09) is blocked by default"),
        0xE0 => Some("USB Wireless/Network Controller class (0xE0) is blocked by default"),
        // CDC Communications: allow ACM serial (subclass 0x02), block Ethernet/MBIM/NCM/ATM/WHCM.
        0x02 => match subclass {
            Some(0x06) => Some("USB CDC-ECM Ethernet network class (0x02/0x06) is blocked by default"),
            Some(0x07) => Some("USB CDC-ATM network class (0x02/0x07) is blocked by default"),
            Some(0x0C) => Some("USB CDC-WHCM network class (0x02/0x0C) is blocked by default"),
            Some(0x0D) => Some("USB CDC-NCM Ethernet network class (0x02/0x0D) is blocked by default"),
            Some(0x0E) => Some("USB CDC-MBIM mobile broadband class (0x02/0x0E) is blocked by default"),
            _ => None,
        },
        // Misc / RNDIS network adapter (class 0xEF, subclass 0x04, protocol 0x01).
        0xEF if subclass == Some(0x04) && protocol == Some(0x01) => {
            Some("USB RNDIS network class (0xEF/0x04/0x01) is blocked by default")
        }
        _ => None,
    }
}

/// Validate a bounded operation timeout in milliseconds.
pub fn validate_timeout_ms(timeout_ms: u64) -> HwResult<Duration> {
    if timeout_ms == 0 {
        return Err(HwError::invalid_input_with_hint(
            "timeout_ms must be greater than 0",
            format!("Pass a value between 1 and {MAX_TIMEOUT_MS}."),
        ));
    }
    if timeout_ms > MAX_TIMEOUT_MS {
        return Err(HwError::invalid_input_with_hint(
            format!("timeout_ms ({timeout_ms}) exceeds maximum allowed ({MAX_TIMEOUT_MS}ms)"),
            format!("Use a bounded timeout <= {MAX_TIMEOUT_MS}ms."),
        ));
    }
    Ok(Duration::from_millis(timeout_ms))
}

/// Format a concise preview of raw bytes for dry-run output.
pub fn format_payload_preview(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.is_empty() {
        return "<empty>".to_string();
    }
    let slice = &bytes[..bytes.len().min(max_bytes)];
    let truncated = bytes.len() > max_bytes;
    let suffix = if truncated {
        format!("... (+{} bytes)", bytes.len() - max_bytes)
    } else {
        String::new()
    };

    if let Ok(text) = std::str::from_utf8(slice) {
        let is_printable = text
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'));
        if is_printable {
            return format!("{text:?}{suffix}");
        }
    }

    format!("0x{}{suffix}", hex::encode(slice))
}

/// Decode a hex payload string, tolerating spaces, underscores, colons, hyphens,
/// and optional `0x` prefixes on tokens or the whole string.
///
/// Each token stands for whole bytes: `0x1 0x2` is `01 02`, and other tokens
/// with an odd number of digits are refused rather than joined with the next.
pub fn decode_hex_bytes(input: &str) -> HwResult<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    const HINT: &str = "Provide even-length hexadecimal bytes such as 'deadbeef' or '0xDE 0xAD'.";
    let mut cleaned = String::with_capacity(trimmed.len());
    for token in trimmed.split(|c: char| c.is_whitespace() || matches!(c, ':' | '-' | '_' | ',')) {
        if token.is_empty() {
            continue;
        }
        let body = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if body.len() == 1 && body.len() < token.len() {
            cleaned.push('0');
        } else if body.len() % 2 != 0 {
            return Err(HwError::invalid_input_with_hint(
                format!("invalid hex payload: '{token}' has an odd number of digits"),
                HINT,
            ));
        }
        cleaned.push_str(body);
    }

    if cleaned.is_empty() {
        return Err(HwError::invalid_input_with_hint(
            format!("invalid hex payload '{trimmed}'"),
            HINT,
        ));
    }

    hex::decode(&cleaned).map_err(|e| {
        HwError::invalid_input_with_hint(
            format!("invalid hex payload: {e}"),
            HINT,
        )
    })
}

/// Decode a standard Base64 payload string (ignoring surrounding whitespace).
pub fn decode_base64_bytes(input: &str) -> HwResult<Vec<u8>> {
    let compact: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .map_err(|e| {
            HwError::invalid_input_with_hint(
                format!("invalid base64 payload: {e}"),
                "Provide standard Base64 encoded data.",
            )
        })
}
