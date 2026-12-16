//! Canonical device identifiers, summaries, selector parsing, and resolution.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::envelope::{HwError, HwResult};

/// Maximum alias indirection depth to prevent cycles.
const MAX_ALIAS_DEPTH: usize = 8;

/// Hardware subsystem kind.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Serial,
    Usb,
    Ble,
    Printer,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Serial => "serial",
            Self::Usb => "usb",
            Self::Ble => "ble",
            Self::Printer => "printer",
        }
    }
}

impl fmt::Display for DeviceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DeviceKind {
    type Err = HwError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "serial" => Ok(Self::Serial),
            "usb" => Ok(Self::Usb),
            "ble" | "bluetooth" => Ok(Self::Ble),
            "printer" | "print" => Ok(Self::Printer),
            other => Err(HwError::invalid_input_with_hint(
                format!("unknown device kind '{other}'"),
                "Expected one of: serial, usb, ble, printer.",
            )),
        }
    }
}

/// Unified summary record returned by `hwctl list` and consumed by `resolve_device`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceSummary {
    pub id: String,
    pub kind: DeviceKind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board_hint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

impl DeviceSummary {
    /// Build a stable canonical ID such as `serial:COM3`, `usb:303a:1001`,
    /// `ble:aa:bb:cc:dd:ee:ff`, or `printer:Microsoft Print to PDF`.
    pub fn canonical_id(kind: DeviceKind, identifier: &str) -> String {
        let normalized = match kind {
            DeviceKind::Usb | DeviceKind::Ble => identifier.trim().to_ascii_lowercase(),
            DeviceKind::Serial | DeviceKind::Printer => identifier.trim().to_string(),
        };
        format!("{}:{}", kind.as_str(), normalized)
    }

    /// Format `vid:pid` in lowercase 4-digit hex if both are present.
    pub fn vid_pid(&self) -> Option<String> {
        match (self.vendor_id, self.product_id) {
            (Some(v), Some(p)) => Some(format!("{v:04x}:{p:04x}")),
            _ => None,
        }
    }

    fn candidate_label(&self) -> String {
        if self.name.is_empty() || self.name.eq_ignore_ascii_case(&self.id) {
            self.id.clone()
        } else {
            format!("{} ({})", self.id, self.name)
        }
    }
}

/// Parsed user/agent device selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSelector {
    pub raw: String,
    pub kind_filter: Option<DeviceKind>,
    pub query: String,
    pub vid_pid: Option<(u16, u16)>,
}

impl DeviceSelector {
    /// Parse a selector string into optional kind filter, query, and optional `VID:PID`.
    pub fn parse(input: &str) -> Self {
        let trimmed = input.trim();
        let (kind_filter, remainder) = match trimmed.split_once(':') {
            Some((prefix, rest)) if !rest.trim().is_empty() => {
                match prefix.to_ascii_lowercase().as_str() {
                    "serial" => (Some(DeviceKind::Serial), rest.trim()),
                    "usb" => (Some(DeviceKind::Usb), rest.trim()),
                    "ble" => (Some(DeviceKind::Ble), rest.trim()),
                    "printer" => (Some(DeviceKind::Printer), rest.trim()),
                    _ => (None, trimmed),
                }
            }
            _ => (None, trimmed),
        };

        let vid_pid = parse_vid_pid(remainder);
        Self {
            raw: trimmed.to_string(),
            kind_filter,
            query: remainder.to_string(),
            vid_pid,
        }
    }
}

/// Parse a `VID:PID` token such as `303a:1001` or `0x303A:0x1001`.
pub fn parse_vid_pid(input: &str) -> Option<(u16, u16)> {
    let mut parts = input.trim().split(':');
    let v_raw = parts.next()?;
    let p_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let v = parse_hex_u16_token(v_raw)?;
    let p = parse_hex_u16_token(p_raw)?;
    Some((v, p))
}

fn parse_hex_u16_token(raw: &str) -> Option<u16> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if (1..=4).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u16::from_str_radix(hex, 16).ok();
        }
        return None;
    }
    if s.len() == 4 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return u16::from_str_radix(s, 16).ok();
    }
    None
}

/// Expand user-defined aliases from `~/.hwctl/config.toml` (with cycle detection).
pub fn expand_alias(selector: &str, aliases: &BTreeMap<String, String>) -> HwResult<String> {
    let mut current = selector.trim().to_string();
    if current.is_empty() {
        return Err(HwError::invalid_input("device selector cannot be empty"));
    }

    for _ in 0..MAX_ALIAS_DEPTH {
        if let Some(next) = aliases.get(&current) {
            let trimmed = next.trim();
            if trimmed.is_empty() {
                return Err(HwError::invalid_input_with_hint(
                    format!("alias '{current}' resolves to an empty target"),
                    "Update or remove the empty alias in ~/.hwctl/config.toml.",
                ));
            }
            current = trimmed.to_string();
            continue;
        }
        let mut ci_matches = aliases
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(&current));
        if let Some((matched_key, first)) = ci_matches.next() {
            if ci_matches.next().is_none() {
                let trimmed = first.trim();
                if trimmed.is_empty() {
                    return Err(HwError::invalid_input_with_hint(
                        format!("alias '{matched_key}' resolves to an empty target"),
                        "Update or remove the empty alias in ~/.hwctl/config.toml.",
                    ));
                }
                current = trimmed.to_string();
                continue;
            }
        }
        return Ok(current);
    }

    Err(HwError::invalid_input_with_hint(
        format!("alias expansion exceeded maximum depth ({MAX_ALIAS_DEPTH}) for '{selector}'"),
        "Check ~/.hwctl/config.toml for cyclic alias definitions.",
    ))
}

/// Resolve a device selector across all available `DeviceSummary` items.
///
/// Matching tiers (first tier with >= 1 match wins):
/// 1. Exact canonical `id` (case-insensitive)
/// 2. Exact `name`, `address`, `serial_number`, or `VID:PID`
/// 3. Unique case-insensitive substring match against `id`, `name`, `address`,
///    `serial_number`, `manufacturer`, `board_hint`, or `VID:PID`
pub fn resolve_device<'a>(
    selector: &str,
    devices: &'a [DeviceSummary],
    aliases: &BTreeMap<String, String>,
) -> HwResult<&'a DeviceSummary> {
    resolve_internal(selector, None, devices, aliases)
}

/// Resolve a device selector restricted to a specific `DeviceKind`.
pub fn resolve_device_for_kind<'a>(
    selector: &str,
    expected_kind: DeviceKind,
    devices: &'a [DeviceSummary],
    aliases: &BTreeMap<String, String>,
) -> HwResult<&'a DeviceSummary> {
    resolve_internal(selector, Some(expected_kind), devices, aliases)
}

fn resolve_internal<'a>(
    selector: &str,
    expected_kind: Option<DeviceKind>,
    devices: &'a [DeviceSummary],
    aliases: &BTreeMap<String, String>,
) -> HwResult<&'a DeviceSummary> {
    let expanded = expand_alias(selector, aliases)?;
    let parsed = DeviceSelector::parse(&expanded);

    if parsed.query.is_empty()
        || matches!(
            parsed.query.to_ascii_lowercase().as_str(),
            "serial:" | "usb:" | "ble:" | "printer:"
        )
    {
        return Err(HwError::invalid_input_with_hint(
            format!("device selector '{selector}' is missing a device identifier"),
            "Provide a device ID, port, address, VID:PID, or alias (e.g. 'serial:COM3' or 'usb:303a:1001').",
        ));
    }

    if let (Some(expected), Some(actual)) = (expected_kind, parsed.kind_filter) {
        if expected != actual {
            return Err(HwError::invalid_input_with_hint(
                format!(
                    "selector '{selector}' targets kind '{actual}', expected '{expected}'"
                ),
                format!("Use a '{expected}:...' selector or matching alias."),
            ));
        }
    }

    let active_kind = expected_kind.or(parsed.kind_filter);
    let pool: Vec<&'a DeviceSummary> = devices
        .iter()
        .filter(|d| active_kind.is_none_or(|k| d.kind == k))
        .collect();

    if pool.is_empty() {
        return Err(HwError::not_found_with_hint(
            format!("no device matched selector '{selector}'"),
            "Run `hwctl list` to inspect available devices.",
        ));
    }

    // Tier 1: Exact canonical ID match (either full raw selector or reconstructed kind:query).
    let expected_canonical = active_kind.map(|k| DeviceSummary::canonical_id(k, &parsed.query));
    let exact_id: Vec<&'a DeviceSummary> = pool
        .iter()
        .copied()
        .filter(|d| {
            d.id.eq_ignore_ascii_case(&parsed.raw)
                || expected_canonical
                    .as_deref()
                    .is_some_and(|cid| d.id.eq_ignore_ascii_case(cid))
        })
        .collect();
    if let Some(res) = check_tier(selector, &exact_id)? {
        return Ok(res);
    }

    // Tier 2: Exact name / address / serial_number / VID:PID match.
    let exact_attr: Vec<&'a DeviceSummary> = pool
        .iter()
        .copied()
        .filter(|d| {
            let vp_match = parsed
                .vid_pid
                .is_some_and(|(v, p)| d.vendor_id == Some(v) && d.product_id == Some(p));
            let name_match = d.name.eq_ignore_ascii_case(&parsed.query);
            let addr_match = d
                .address
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case(&parsed.query));
            let serial_match = d
                .serial_number
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&parsed.query));
            vp_match || name_match || addr_match || serial_match
        })
        .collect();
    if let Some(res) = check_tier(selector, &exact_attr)? {
        return Ok(res);
    }

    // Tier 3: Unique case-insensitive substring match across descriptive fields.
    let needle = parsed.query.to_ascii_lowercase();
    let substr_matches: Vec<&'a DeviceSummary> = pool
        .iter()
        .copied()
        .filter(|d| {
            d.id.to_ascii_lowercase().contains(&needle)
                || d.name.to_ascii_lowercase().contains(&needle)
                || d.address
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(&needle))
                || d.serial_number
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&needle))
                || d.manufacturer
                    .as_deref()
                    .is_some_and(|m| m.to_ascii_lowercase().contains(&needle))
                || d.board_hint
                    .as_deref()
                    .is_some_and(|b| b.to_ascii_lowercase().contains(&needle))
                || d.vid_pid()
                    .is_some_and(|vp| vp.to_ascii_lowercase().contains(&needle))
        })
        .collect();
    if let Some(res) = check_tier(selector, &substr_matches)? {
        return Ok(res);
    }

    Err(HwError::not_found_with_hint(
        format!("no device matched selector '{selector}'"),
        "Run `hwctl list` to see available devices and canonical IDs.",
    ))
}

fn check_tier<'a>(
    selector: &str,
    matches: &[&'a DeviceSummary],
) -> HwResult<Option<&'a DeviceSummary>> {
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches[0])),
        _ => Err(HwError::ambiguous(
            selector,
            matches.iter().map(|d| d.candidate_label()).collect(),
        )),
    }
}
