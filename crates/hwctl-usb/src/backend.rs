//! Core USB backend orchestration: canonical ID assignment, registry
//! enrichment, bus topology grouping, selector resolution, safety policy
//! enforcement, and dry-run preview construction.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use hwctl_core::device::{resolve_device_for_kind, DeviceKind, DeviceSummary};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::registry::{lookup_usb_device, lookup_usb_vendor};
use hwctl_core::safety::{
    check_protected_tunnel_names, format_payload_preview, usb_class_name, validate_timeout_ms,
    ActionPreview, ApplyMode, SafetyCheck, UsbClassDescriptor, UsbSafetyPolicy,
};
use hwctl_core::traits::{
    UsbBackend, UsbBusNode, UsbConfigurationInfo, UsbControlRequest, UsbControlResult,
    UsbDeviceDetail, UsbDeviceInfo, UsbReadRequest, UsbReadResult, UsbWriteRequest, UsbWriteResult,
};
use nusb::transfer::{ControlType, Recipient};
use serde_json::json;

use crate::nusb_transport::NusbTransport;

/// Maximum bytes included in human-readable payload previews.
const MAX_PREVIEW_BYTES: usize = 64;

/// Direction decoded from bit 7 of a USB `bmRequestType` byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlDirection {
    Out,
    In,
}

impl ControlDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Out => "out",
            Self::In => "in",
        }
    }
}

/// Decoded USB SETUP packet fields for a control transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlSetup {
    pub request_type_raw: u8,
    pub direction: ControlDirection,
    pub control_type: ControlType,
    pub recipient: Recipient,
    pub request: u8,
    pub value: u16,
    pub index: u16,
}

/// Low-level transport abstraction implemented by [`NusbTransport`] and [`crate::MockUsbTransport`].
pub trait UsbTransport: Send + Sync {
    /// Enumerate all connected USB devices (raw metadata before canonical ID disambiguation).
    fn list_raw_devices(&self) -> HwResult<Vec<UsbDeviceInfo>>;

    /// Inspect full configuration, interface, and endpoint descriptors for a resolved device.
    fn inspect_device(&self, device: &UsbDeviceInfo) -> HwResult<UsbDeviceDetail>;

    /// Perform a bounded IN transfer on a bulk or interrupt endpoint.
    fn read_endpoint(
        &self,
        device: &UsbDeviceInfo,
        interface: u8,
        endpoint: u8,
        length: usize,
        timeout: Duration,
    ) -> HwResult<Vec<u8>>;

    /// Perform a bounded OUT transfer on a bulk or interrupt endpoint.
    fn write_endpoint(
        &self,
        device: &UsbDeviceInfo,
        interface: u8,
        endpoint: u8,
        payload: &[u8],
        timeout: Duration,
    ) -> HwResult<usize>;

    /// Perform a bounded control IN or OUT transfer on endpoint 0.
    fn control_transfer(
        &self,
        device: &UsbDeviceInfo,
        setup: ControlSetup,
        data_out: Option<&[u8]>,
        read_len: usize,
        timeout: Duration,
    ) -> HwResult<Vec<u8>>;
}

/// Pure-Rust [`UsbBackend`] implementation backed by `nusb` (or an injected [`UsbTransport`]).
pub struct NusbBackend {
    transport: Arc<dyn UsbTransport>,
    aliases: BTreeMap<String, String>,
}

impl Default for NusbBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NusbBackend {
    /// Create a live USB backend using the pure-Rust `nusb` transport.
    pub fn new() -> Self {
        Self {
            transport: Arc::new(NusbTransport::new()),
            aliases: BTreeMap::new(),
        }
    }

    /// Create a USB backend using a custom or mock [`UsbTransport`].
    pub fn with_transport(transport: Arc<dyn UsbTransport>) -> Self {
        Self {
            transport,
            aliases: BTreeMap::new(),
        }
    }

    /// Attach device aliases from `~/.hwctl/config.toml` for selector resolution.
    pub fn with_aliases(mut self, aliases: BTreeMap<String, String>) -> Self {
        self.aliases = aliases;
        self
    }

    /// Resolve a user/agent selector against currently enumerated USB devices.
    fn resolve_target(&self, target: &str) -> HwResult<UsbDeviceInfo> {
        let devices = self.list_devices()?;
        let summaries: Vec<DeviceSummary> =
            devices.iter().map(UsbDeviceInfo::to_device_summary).collect();
        let matched = resolve_device_for_kind(target, DeviceKind::Usb, &summaries, &self.aliases)?;
        devices
            .into_iter()
            .find(|d| d.id == matched.id)
            .ok_or_else(|| HwError::not_found(format!("USB device '{}' not found", matched.id)))
    }

    /// Fetch full descriptor details when possible (best-effort for safety checks so
    /// devices whose OS driver blocks opening still get evaluated via enumeration data).
    fn inspect_best_effort(&self, device: &UsbDeviceInfo) -> Option<UsbDeviceDetail> {
        self.transport.inspect_device(device).ok()
    }
}

impl UsbBackend for NusbBackend {
    fn list_devices(&self) -> HwResult<Vec<UsbDeviceInfo>> {
        let mut devices = self.transport.list_raw_devices()?;
        for dev in &mut devices {
            enrich_device_info(dev);
        }
        assign_canonical_ids(&mut devices);
        devices.sort_by(|a, b| {
            a.bus_id
                .cmp(&b.bus_id)
                .then(a.device_address.cmp(&b.device_address))
                .then(a.vid.cmp(&b.vid))
                .then(a.pid.cmp(&b.pid))
                .then(a.id.cmp(&b.id))
        });
        Ok(devices)
    }

    fn device_info(&self, target: &str) -> HwResult<UsbDeviceDetail> {
        let resolved = self.resolve_target(target)?;
        let mut detail = self.transport.inspect_device(&resolved)?;
        // Preserve resolved canonical ID and registry enrichment.
        detail.device.id = resolved.id;
        enrich_device_info(&mut detail.device);
        if detail.device.interfaces.is_empty() {
            detail.device.interfaces = collect_config_interface_classes(&detail.configurations);
        }
        Ok(detail)
    }

    fn device_tree(&self) -> HwResult<Vec<UsbBusNode>> {
        let devices = self.list_devices()?;
        Ok(build_device_tree(devices))
    }

    fn read(&self, req: &UsbReadRequest) -> HwResult<UsbReadResult> {
        let timeout = validate_timeout_ms(req.timeout_ms)?;
        validate_read_request(req)?;

        let device = self.resolve_target(&req.target)?;
        // Unconditional ADR-006 tunnel/proxy protection even on reads (claiming an
        // interface can disrupt an active tunnel driver).
        let detail = self.inspect_best_effort(&device);
        let all_strings = collect_device_strings(&device, detail.as_ref());
        check_protected_tunnel_names(&device.id, &all_strings)?;

        let mut data =
            self.transport
                .read_endpoint(&device, req.interface, req.endpoint, req.length, timeout)?;
        if data.len() > req.length {
            data.truncate(req.length);
        }

        let utf8_preview = utf8_preview_from_bytes(&data);
        Ok(UsbReadResult {
            target: device.id,
            interface: req.interface,
            endpoint: req.endpoint,
            bytes_read: data.len(),
            raw_hex: hex::encode(&data),
            utf8_preview,
        })
    }

    fn write(&self, req: &UsbWriteRequest, mode: ApplyMode) -> HwResult<UsbWriteResult> {
        let timeout = validate_timeout_ms(req.timeout_ms)?;
        validate_write_request(req)?;

        let device = self.resolve_target(&req.target)?;
        let detail = self.inspect_best_effort(&device);
        let checks = evaluate_safety_policy(&device, detail.as_ref(), req.allow_system_device)?;

        if mode.is_dry_run() {
            let preview = build_write_preview(&device, req, checks);
            return Ok(UsbWriteResult {
                dry_run: true,
                target: device.id,
                interface: req.interface,
                endpoint: req.endpoint,
                bytes_written: 0,
                preview: Some(preview),
            });
        }

        let bytes_written = self.transport.write_endpoint(
            &device,
            req.interface,
            req.endpoint,
            &req.payload,
            timeout,
        )?;

        Ok(UsbWriteResult {
            dry_run: false,
            target: device.id,
            interface: req.interface,
            endpoint: req.endpoint,
            bytes_written,
            preview: None,
        })
    }

    fn control(&self, req: &UsbControlRequest, mode: ApplyMode) -> HwResult<UsbControlResult> {
        let timeout = validate_timeout_ms(req.timeout_ms)?;
        let setup = validate_control_request(req)?;

        let device = self.resolve_target(&req.target)?;
        let detail = self.inspect_best_effort(&device);
        let checks = evaluate_safety_policy(&device, detail.as_ref(), req.allow_system_device)?;

        if mode.is_dry_run() {
            let preview = build_control_preview(&device, req, setup, checks);
            return Ok(UsbControlResult {
                dry_run: true,
                target: device.id,
                direction: setup.direction.as_str().to_string(),
                bytes_transferred: 0,
                data_in_hex: None,
                preview: Some(preview),
            });
        }

        let read_len = match setup.direction {
            ControlDirection::In => req.read_len.unwrap_or(0),
            ControlDirection::Out => 0,
        };
        let data_out = match setup.direction {
            ControlDirection::In => None,
            ControlDirection::Out => Some(req.data_out.as_deref().unwrap_or(&[])),
        };

        let response = self
            .transport
            .control_transfer(&device, setup, data_out, read_len, timeout)?;

        match setup.direction {
            ControlDirection::In => Ok(UsbControlResult {
                dry_run: false,
                target: device.id,
                direction: "in".to_string(),
                bytes_transferred: response.len(),
                data_in_hex: Some(hex::encode(&response)),
                preview: None,
            }),
            ControlDirection::Out => Ok(UsbControlResult {
                dry_run: false,
                target: device.id,
                direction: "out".to_string(),
                bytes_transferred: data_out.map_or(0, <[u8]>::len),
                data_in_hex: None,
                preview: None,
            }),
        }
    }
}

/// Populate `class_name`, `known_vendor`, `known_product`, and `board_hint`
/// from `hwctl_core::{registry, safety}`.
pub fn enrich_device_info(device: &mut UsbDeviceInfo) {
    if device.class_name.is_empty() {
        device.class_name = usb_class_name(device.device_class).to_string();
    }

    if let Some(known) = lookup_usb_device(device.vid, device.pid) {
        if device.known_vendor.is_none() {
            device.known_vendor = Some(known.vendor.to_string());
        }
        if device.known_product.is_none() {
            device.known_product = Some(known.product.to_string());
        }
        if device.board_hint.is_none() {
            device.board_hint = known.board_family.map(str::to_string);
        }
    } else if device.known_vendor.is_none() {
        device.known_vendor = lookup_usb_vendor(device.vid).map(str::to_string);
    }
}

/// Assign stable canonical IDs (`usb:vvvv:pppp`, or `usb:vvvv:pppp@bus:addr`
/// when multiple devices share the same `VID:PID`).
pub fn assign_canonical_ids(devices: &mut [UsbDeviceInfo]) {
    let mut counts: HashMap<(u16, u16), usize> = HashMap::new();
    for dev in devices.iter() {
        *counts.entry((dev.vid, dev.pid)).or_insert(0) += 1;
    }

    for dev in devices.iter_mut() {
        let count = counts.get(&(dev.vid, dev.pid)).copied().unwrap_or(1);
        let ident = if count > 1 {
            format!(
                "{:04x}:{:04x}@{}:{:03}",
                dev.vid, dev.pid, dev.bus_id, dev.device_address
            )
        } else {
            format!("{:04x}:{:04x}", dev.vid, dev.pid)
        };
        dev.id = DeviceSummary::canonical_id(DeviceKind::Usb, &ident);
    }
}

/// Group USB devices into a deterministic bus-sorted topology tree.
pub fn build_device_tree(devices: Vec<UsbDeviceInfo>) -> Vec<UsbBusNode> {
    let mut grouped: BTreeMap<String, Vec<UsbDeviceInfo>> = BTreeMap::new();
    for dev in devices {
        grouped.entry(dev.bus_id.clone()).or_default().push(dev);
    }

    grouped
        .into_iter()
        .map(|(bus_id, mut devs)| {
            devs.sort_by(|a, b| {
                a.device_address
                    .cmp(&b.device_address)
                    .then(a.vid.cmp(&b.vid))
                    .then(a.pid.cmp(&b.pid))
                    .then(a.id.cmp(&b.id))
            });
            UsbBusNode {
                bus_id,
                devices: devs,
            }
        })
        .collect()
}

/// Decode a USB `bmRequestType` byte into `(direction, control_type, recipient)`.
pub fn parse_bm_request_type(
    bm_request_type: u8,
) -> HwResult<(ControlDirection, ControlType, Recipient)> {
    let direction = if bm_request_type & 0x80 != 0 {
        ControlDirection::In
    } else {
        ControlDirection::Out
    };

    let control_type = match (bm_request_type >> 5) & 0x03 {
        0 => ControlType::Standard,
        1 => ControlType::Class,
        2 => ControlType::Vendor,
        _ => {
            return Err(HwError::invalid_input_with_hint(
                format!("reserved USB control request type bits in bmRequestType 0x{bm_request_type:02x}"),
                "Bits 6..5 of --request-type must be 0 (Standard), 1 (Class), or 2 (Vendor).",
            ));
        }
    };

    let recipient = match bm_request_type & 0x1f {
        0 => Recipient::Device,
        1 => Recipient::Interface,
        2 => Recipient::Endpoint,
        3 => Recipient::Other,
        other => {
            return Err(HwError::invalid_input_with_hint(
                format!(
                    "reserved USB control recipient (0x{other:02x}) in bmRequestType 0x{bm_request_type:02x}"
                ),
                "Bits 4..0 of --request-type must be 0 (Device), 1 (Interface), 2 (Endpoint), or 3 (Other).",
            ));
        }
    };

    Ok((direction, control_type, recipient))
}

fn validate_read_request(req: &UsbReadRequest) -> HwResult<()> {
    if req.length == 0 {
        return Err(HwError::invalid_input_with_hint(
            "USB read length must be greater than 0",
            "Pass --len with a positive byte count (e.g. --len 64).",
        ));
    }
    if req.endpoint & 0x80 == 0 {
        return Err(HwError::invalid_input_with_hint(
            format!(
                "endpoint 0x{:02x} is an OUT endpoint; USB read requires an IN endpoint (bit 7 set)",
                req.endpoint
            ),
            "Use an IN endpoint address >= 0x81 (e.g. 0x81, 0x82). Run `hwctl usb info <target>` to inspect endpoints.",
        ));
    }
    if req.endpoint & 0x0f == 0 {
        return Err(HwError::invalid_input_with_hint(
            format!(
                "endpoint 0x{:02x} targets endpoint 0 (control); use `usb control` instead",
                req.endpoint
            ),
            "Specify a non-zero bulk or interrupt IN endpoint (e.g. 0x81).",
        ));
    }
    Ok(())
}

fn validate_write_request(req: &UsbWriteRequest) -> HwResult<()> {
    if req.endpoint & 0x80 != 0 {
        return Err(HwError::invalid_input_with_hint(
            format!(
                "endpoint 0x{:02x} is an IN endpoint; USB write requires an OUT endpoint (bit 7 clear)",
                req.endpoint
            ),
            "Use an OUT endpoint address between 0x01 and 0x0f (e.g. 0x01, 0x02). Run `hwctl usb info <target>` to inspect endpoints.",
        ));
    }
    if req.endpoint & 0x0f == 0 {
        return Err(HwError::invalid_input_with_hint(
            "endpoint 0x00 targets endpoint 0 (control); use `usb control` instead",
            "Specify a non-zero bulk or interrupt OUT endpoint (e.g. 0x01).",
        ));
    }
    Ok(())
}

fn validate_control_request(req: &UsbControlRequest) -> HwResult<ControlSetup> {
    let (direction, control_type, recipient) = parse_bm_request_type(req.request_type)?;

    match direction {
        ControlDirection::In => {
            if let Some(ref data) = req.data_out {
                if !data.is_empty() {
                    return Err(HwError::invalid_input_with_hint(
                        "control IN transfer (bmRequestType bit 7 = 1) cannot carry data_out payload",
                        "Pass --len N for IN transfers, or clear bit 7 of --request-type for OUT transfers.",
                    ));
                }
            }
            if let Some(len) = req.read_len {
                if len > u16::MAX as usize {
                    return Err(HwError::invalid_input_with_hint(
                        format!("control IN read_len ({len}) exceeds USB wLength maximum ({})", u16::MAX),
                        "Specify a length between 0 and 65535 bytes.",
                    ));
                }
            }
        }
        ControlDirection::Out => {
            if req.read_len.is_some_and(|n| n > 0) {
                return Err(HwError::invalid_input_with_hint(
                    "control OUT transfer (bmRequestType bit 7 = 0) cannot request read_len > 0",
                    "Set bit 7 of --request-type for IN transfers, or omit --len for OUT transfers.",
                ));
            }
            if let Some(ref data) = req.data_out {
                if data.len() > u16::MAX as usize {
                    return Err(HwError::invalid_input_with_hint(
                        format!(
                            "control OUT payload ({} bytes) exceeds USB wLength maximum ({})",
                            data.len(),
                            u16::MAX
                        ),
                        "Reduce payload size to at most 65535 bytes.",
                    ));
                }
            }
        }
    }

    Ok(ControlSetup {
        request_type_raw: req.request_type,
        direction,
        control_type,
        recipient,
        request: req.request,
        value: req.value,
        index: req.index,
    })
}

fn collect_config_interface_classes(
    configurations: &[UsbConfigurationInfo],
) -> Vec<UsbClassDescriptor> {
    let mut classes = Vec::new();
    for cfg in configurations {
        for iface in &cfg.interfaces {
            let desc = UsbClassDescriptor::new(iface.class, iface.subclass, iface.protocol);
            if !classes.contains(&desc) {
                classes.push(desc);
            }
        }
    }
    classes
}

fn collect_device_strings<'a>(
    device: &'a UsbDeviceInfo,
    detail: Option<&'a UsbDeviceDetail>,
) -> Vec<&'a str> {
    let mut all_strings: Vec<&str> = Vec::new();
    if let Some(s) = device.product.as_deref() {
        all_strings.push(s);
    }
    if let Some(s) = device.manufacturer.as_deref() {
        all_strings.push(s);
    }
    if let Some(s) = device.known_product.as_deref() {
        all_strings.push(s);
    }
    if let Some(s) = device.known_vendor.as_deref() {
        all_strings.push(s);
    }
    if let Some(d) = detail {
        if let Some(s) = d.device.product.as_deref() {
            all_strings.push(s);
        }
        if let Some(s) = d.device.manufacturer.as_deref() {
            all_strings.push(s);
        }
        if let Some(s) = d.device.known_product.as_deref() {
            all_strings.push(s);
        }
        if let Some(s) = d.device.known_vendor.as_deref() {
            all_strings.push(s);
        }
        for cfg in &d.configurations {
            if let Some(s) = cfg.description.as_deref() {
                all_strings.push(s);
            }
            for iface in &cfg.interfaces {
                if let Some(s) = iface.description.as_deref() {
                    all_strings.push(s);
                }
            }
        }
    }
    all_strings
}

fn evaluate_safety_policy(
    device: &UsbDeviceInfo,
    detail: Option<&UsbDeviceDetail>,
    allow_system_device: bool,
) -> HwResult<Vec<SafetyCheck>> {
    let policy = UsbSafetyPolicy::new(allow_system_device);
    let device_desc = UsbClassDescriptor::new(
        device.device_class,
        device.device_subclass,
        device.device_protocol,
    );

    let mut all_interfaces = device.interfaces.clone();
    if let Some(d) = detail {
        for iface in &d.device.interfaces {
            if !all_interfaces.contains(iface) {
                all_interfaces.push(*iface);
            }
        }
        for desc in collect_config_interface_classes(&d.configurations) {
            if !all_interfaces.contains(&desc) {
                all_interfaces.push(desc);
            }
        }
    }

    // Check unconditional ADR-006 protection across every descriptive string on the device.
    let all_strings = collect_device_strings(device, detail);
    check_protected_tunnel_names(&device.id, &all_strings)?;

    let product_name = device
        .product
        .as_deref()
        .or_else(|| detail.and_then(|d| d.device.product.as_deref()));

    policy.check_device(&device.id, device_desc, &all_interfaces, product_name)?;
    policy.check_network_adapter_names(&device.id, &all_strings)?;

    let mut checks = vec![SafetyCheck::pass(
        "adr_006_tunnel_guard",
        "Device is not a protected tunnel/proxy adapter (sing-box/wintun/tap-windows).",
    )];

    if allow_system_device {
        let override_summary = if device.device_class == 0x00 && !all_interfaces.is_empty() {
            let mut iface_labels: Vec<String> = Vec::new();
            for iface in &all_interfaces {
                let label = format!("0x{:02x} ({})", iface.class, usb_class_name(iface.class));
                if !iface_labels.contains(&label) {
                    iface_labels.push(label);
                }
            }
            format!("interface class(es) {}", iface_labels.join(", "))
        } else {
            format!("class 0x{:02x} ({})", device.device_class, device.class_name)
        };
        checks.push(SafetyCheck::pass(
            "usb_class_policy",
            format!(
                "System device class override (--allow-system-device) active for {override_summary}."
            ),
        ));
    } else {
        checks.push(SafetyCheck::pass(
            "usb_class_policy",
            format!(
                "Device class 0x{:02x} ({}) and {} interface descriptor(s) passed USB safety policy.",
                device.device_class,
                device.class_name,
                all_interfaces.len()
            ),
        ));
    }

    Ok(checks)
}

fn build_write_preview(
    device: &UsbDeviceInfo,
    req: &UsbWriteRequest,
    checks: Vec<SafetyCheck>,
) -> ActionPreview {
    let summary = format!(
        "Write {} byte(s) to USB device {} ({:04x}:{:04x}) interface {} endpoint 0x{:02x}",
        req.payload.len(),
        device.id,
        device.vid,
        device.pid,
        req.interface,
        req.endpoint,
    );

    let mut preview = ActionPreview::new("usb.write", &device.id, summary)
        .with_bytes_len(req.payload.len())
        .with_payload_preview(format_payload_preview(&req.payload, MAX_PREVIEW_BYTES))
        .with_detail("vid_pid", json!(format!("{:04x}:{:04x}", device.vid, device.pid)))
        .with_detail("bus_id", json!(device.bus_id))
        .with_detail("device_address", json!(device.device_address))
        .with_detail("interface", json!(req.interface))
        .with_detail("endpoint", json!(format!("0x{:02x}", req.endpoint)))
        .with_detail("timeout_ms", json!(req.timeout_ms))
        .with_detail("allow_system_device", json!(req.allow_system_device));

    for check in checks {
        preview = preview.with_check(check);
    }

    preview
}

fn build_control_preview(
    device: &UsbDeviceInfo,
    req: &UsbControlRequest,
    setup: ControlSetup,
    checks: Vec<SafetyCheck>,
) -> ActionPreview {
    let (summary, bytes_len, payload_preview) = match setup.direction {
        ControlDirection::In => {
            let len = req.read_len.unwrap_or(0);
            (
                format!(
                    "Control IN transfer (bmRequestType=0x{:02x}, bRequest=0x{:02x}, wValue=0x{:04x}, wIndex=0x{:04x}, wLength={}) on {} ({:04x}:{:04x})",
                    setup.request_type_raw,
                    setup.request,
                    setup.value,
                    setup.index,
                    len,
                    device.id,
                    device.vid,
                    device.pid,
                ),
                len,
                None,
            )
        }
        ControlDirection::Out => {
            let data = req.data_out.as_deref().unwrap_or(&[]);
            (
                format!(
                    "Control OUT transfer (bmRequestType=0x{:02x}, bRequest=0x{:02x}, wValue=0x{:04x}, wIndex=0x{:04x}, {} byte(s)) on {} ({:04x}:{:04x})",
                    setup.request_type_raw,
                    setup.request,
                    setup.value,
                    setup.index,
                    data.len(),
                    device.id,
                    device.vid,
                    device.pid,
                ),
                data.len(),
                Some(format_payload_preview(data, MAX_PREVIEW_BYTES)),
            )
        }
    };

    let mut preview = ActionPreview::new("usb.control", &device.id, summary)
        .with_bytes_len(bytes_len)
        .with_detail("vid_pid", json!(format!("{:04x}:{:04x}", device.vid, device.pid)))
        .with_detail("direction", json!(setup.direction.as_str()))
        .with_detail(
            "request_type",
            json!(format!("0x{:02x}", setup.request_type_raw)),
        )
        .with_detail("request", json!(format!("0x{:02x}", setup.request)))
        .with_detail("value", json!(format!("0x{:04x}", setup.value)))
        .with_detail("index", json!(format!("0x{:04x}", setup.index)))
        .with_detail("timeout_ms", json!(req.timeout_ms))
        .with_detail("allow_system_device", json!(req.allow_system_device));

    if let Some(p) = payload_preview {
        preview = preview.with_payload_preview(p);
    }
    for check in checks {
        preview = preview.with_check(check);
    }

    preview
}

fn utf8_preview_from_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let printable = text
        .chars()
        .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'));
    if printable {
        Some(text.to_string())
    } else {
        None
    }
}
