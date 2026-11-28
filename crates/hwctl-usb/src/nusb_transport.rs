//! Real pure-Rust USB transport implementation backed by [`nusb`].

use std::time::Duration;

use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::safety::{usb_class_name, UsbClassDescriptor};
use hwctl_core::traits::{
    UsbConfigurationInfo, UsbDeviceDetail, UsbDeviceInfo, UsbEndpointInfo, UsbInterfaceInfo,
};
use nusb::descriptors::language_id::US_ENGLISH;
use nusb::descriptors::TransferType;
use nusb::transfer::{
    Buffer, Bulk, ControlIn, ControlOut, Direction, In, Interrupt, Out, Recipient, TransferError,
};
use nusb::{ErrorKind, MaybeFuture, Speed};

use crate::backend::{ControlDirection, ControlSetup, UsbTransport};

/// Short timeout used for optional string descriptor lookups during `usb info`.
const STRING_DESC_TIMEOUT: Duration = Duration::from_millis(500);

/// Pure-Rust `nusb`-based implementation of [`UsbTransport`].
#[derive(Debug, Default, Clone, Copy)]
pub struct NusbTransport;

impl NusbTransport {
    pub const fn new() -> Self {
        Self
    }

    fn find_nusb_device(&self, target: &UsbDeviceInfo) -> HwResult<nusb::DeviceInfo> {
        let devices = nusb::list_devices()
            .wait()
            .map_err(|e| map_nusb_error("list USB devices", e))?;

        let mut candidates: Vec<nusb::DeviceInfo> = devices
            .filter(|d| {
                d.vendor_id() == target.vid
                    && d.product_id() == target.pid
                    && d.bus_id() == target.bus_id
                    && d.device_address() == target.device_address
            })
            .collect();

        if candidates.len() > 1 {
            if let Some(ref serial) = target.serial_number {
                let exact: Vec<nusb::DeviceInfo> = candidates
                    .iter()
                    .filter(|d| d.serial_number() == Some(serial.as_str()))
                    .cloned()
                    .collect();
                if !exact.is_empty() {
                    candidates = exact;
                }
            }
        }

        candidates.into_iter().next().ok_or_else(|| {
            HwError::not_found_with_hint(
                format!(
                    "USB device '{}' ({:04x}:{:04x} on bus {} addr {}) is no longer connected",
                    target.id, target.vid, target.pid, target.bus_id, target.device_address
                ),
                "Run `hwctl usb list` to refresh connected devices.",
            )
        })
    }
}

impl UsbTransport for NusbTransport {
    fn list_raw_devices(&self) -> HwResult<Vec<UsbDeviceInfo>> {
        let iter = nusb::list_devices()
            .wait()
            .map_err(|e| map_nusb_error("enumerate USB devices", e))?;

        Ok(iter.map(|dev| convert_device_info(&dev)).collect())
    }

    fn inspect_device(&self, target: &UsbDeviceInfo) -> HwResult<UsbDeviceDetail> {
        let nusb_info = self.find_nusb_device(target)?;
        let mut info = convert_device_info(&nusb_info);
        info.id = target.id.clone();

        // Attempt to fetch cached/uncached string descriptors (especially manufacturer on Windows).
        if info.manufacturer.is_none() {
            if let Ok(Some(s)) = nusb_info.get_manufacturer_string().wait() {
                if !s.trim().is_empty() {
                    info.manufacturer = Some(s);
                }
            }
        }
        if info.product.is_none() {
            if let Ok(Some(s)) = nusb_info.get_product_string().wait() {
                if !s.trim().is_empty() {
                    info.product = Some(s);
                }
            }
        }
        if info.serial_number.is_none() {
            if let Ok(Some(s)) = nusb_info.get_serial_number_string().wait() {
                if !s.trim().is_empty() {
                    info.serial_number = Some(s);
                }
            }
        }

        let configurations = match nusb_info.open().wait() {
            Ok(device) => {
                let dev_desc = device.device_descriptor();
                let power_unit_ma: u16 = if dev_desc.usb_version() >= 0x0300 { 8 } else { 2 };

                let mut configs = Vec::new();
                for cfg in device.configurations() {
                    let description = cfg.string_index().and_then(|idx| {
                        device
                            .get_string_descriptor(idx, US_ENGLISH, STRING_DESC_TIMEOUT)
                            .wait()
                            .ok()
                    });

                    let mut interfaces = Vec::new();
                    for iface in cfg.interface_alt_settings() {
                        let iface_desc = iface.string_index().and_then(|idx| {
                            device
                                .get_string_descriptor(idx, US_ENGLISH, STRING_DESC_TIMEOUT)
                                .wait()
                                .ok()
                        });

                        let endpoints: Vec<UsbEndpointInfo> = iface
                            .endpoints()
                            .map(|ep| UsbEndpointInfo {
                                address: ep.address(),
                                direction: match ep.direction() {
                                    Direction::In => "in".to_string(),
                                    Direction::Out => "out".to_string(),
                                },
                                transfer_type: format_transfer_type(ep.transfer_type()).to_string(),
                                max_packet_size: ep.max_packet_size().min(u16::MAX as usize) as u16,
                                interval: ep.interval(),
                            })
                            .collect();

                        interfaces.push(UsbInterfaceInfo {
                            interface_number: iface.interface_number(),
                            alternate_setting: iface.alternate_setting(),
                            class: iface.class(),
                            subclass: iface.subclass(),
                            protocol: iface.protocol(),
                            class_name: usb_class_name(iface.class()).to_string(),
                            description: iface_desc,
                            endpoints,
                        });
                    }

                    configs.push(UsbConfigurationInfo {
                        configuration_value: cfg.configuration_value(),
                        description,
                        max_power_ma: u16::from(cfg.max_power()).saturating_mul(power_unit_ma),
                        interfaces,
                    });
                }

                // Backfill interface class summary if OS enumeration did not expose them.
                if info.interfaces.is_empty() {
                    if let Ok(active) = device.active_configuration() {
                        info.interfaces = active
                            .interfaces()
                            .map(|group| {
                                let alt = group.first_alt_setting();
                                UsbClassDescriptor::new(alt.class(), alt.subclass(), alt.protocol())
                            })
                            .collect();
                    }
                }

                configs
            }
            Err(_) => {
                // Fall back to enumeration-level interface summary if opening the device is blocked.
                let fallback_ifaces: Vec<UsbInterfaceInfo> = nusb_info
                    .interfaces()
                    .map(|i| UsbInterfaceInfo {
                        interface_number: i.interface_number(),
                        alternate_setting: 0,
                        class: i.class(),
                        subclass: i.subclass(),
                        protocol: i.protocol(),
                        class_name: usb_class_name(i.class()).to_string(),
                        description: i.interface_string().map(str::to_string),
                        endpoints: Vec::new(),
                    })
                    .collect();

                if fallback_ifaces.is_empty() {
                    Vec::new()
                } else {
                    vec![UsbConfigurationInfo {
                        configuration_value: 1,
                        description: None,
                        max_power_ma: 0,
                        interfaces: fallback_ifaces,
                    }]
                }
            }
        };

        Ok(UsbDeviceDetail {
            device: info,
            configurations,
        })
    }

    fn read_endpoint(
        &self,
        device_info: &UsbDeviceInfo,
        interface_num: u8,
        endpoint_addr: u8,
        length: usize,
        timeout: Duration,
    ) -> HwResult<Vec<u8>> {
        let nusb_info = self.find_nusb_device(device_info)?;
        let device = nusb_info
            .open()
            .wait()
            .map_err(|e| map_nusb_error("open USB device", e))?;
        let interface = device
            .claim_interface(interface_num)
            .wait()
            .map_err(|e| map_claim_error(interface_num, e))?;

        let transfer_type = find_endpoint_transfer_type(&interface, interface_num, endpoint_addr)?;
        let timeout_ms = timeout.as_millis() as u64;

        match transfer_type {
            TransferType::Bulk => {
                let mut ep = interface
                    .endpoint::<Bulk, In>(endpoint_addr)
                    .map_err(|e| map_nusb_error("open bulk IN endpoint", e))?;
                let req_len = align_in_length(length, ep.max_packet_size())?;
                let completion = ep.transfer_blocking(Buffer::new(req_len), timeout);
                completion
                    .status
                    .map_err(|e| map_transfer_error("usb read", timeout_ms, e))?;
                Ok(completion.buffer.into_vec())
            }
            TransferType::Interrupt => {
                let mut ep = interface
                    .endpoint::<Interrupt, In>(endpoint_addr)
                    .map_err(|e| map_nusb_error("open interrupt IN endpoint", e))?;
                let req_len = align_in_length(length, ep.max_packet_size())?;
                let completion = ep.transfer_blocking(Buffer::new(req_len), timeout);
                completion
                    .status
                    .map_err(|e| map_transfer_error("usb read", timeout_ms, e))?;
                Ok(completion.buffer.into_vec())
            }
            TransferType::Control => Err(HwError::invalid_input_with_hint(
                format!("endpoint 0x{endpoint_addr:02x} is a control endpoint"),
                "Use `hwctl usb control` for control transfers.",
            )),
            TransferType::Isochronous => Err(HwError::unsupported(
                format!("isochronous USB read on endpoint 0x{endpoint_addr:02x}"),
                Some("Only bulk and interrupt endpoints are supported for `usb read`.".to_string()),
            )),
        }
    }

    fn write_endpoint(
        &self,
        device_info: &UsbDeviceInfo,
        interface_num: u8,
        endpoint_addr: u8,
        payload: &[u8],
        timeout: Duration,
    ) -> HwResult<usize> {
        let nusb_info = self.find_nusb_device(device_info)?;
        let device = nusb_info
            .open()
            .wait()
            .map_err(|e| map_nusb_error("open USB device", e))?;
        let interface = device
            .claim_interface(interface_num)
            .wait()
            .map_err(|e| map_claim_error(interface_num, e))?;

        let transfer_type = find_endpoint_transfer_type(&interface, interface_num, endpoint_addr)?;
        let timeout_ms = timeout.as_millis() as u64;

        if u32::try_from(payload.len()).is_err() {
            return Err(HwError::invalid_input(format!(
                "USB write payload length ({}) exceeds maximum buffer size ({})",
                payload.len(),
                u32::MAX
            )));
        }

        match transfer_type {
            TransferType::Bulk => {
                let mut ep = interface
                    .endpoint::<Bulk, Out>(endpoint_addr)
                    .map_err(|e| map_nusb_error("open bulk OUT endpoint", e))?;
                let completion = ep.transfer_blocking(Buffer::from(payload.to_vec()), timeout);
                completion
                    .status
                    .map_err(|e| map_transfer_error("usb write", timeout_ms, e))?;
                Ok(completion.actual_len)
            }
            TransferType::Interrupt => {
                let mut ep = interface
                    .endpoint::<Interrupt, Out>(endpoint_addr)
                    .map_err(|e| map_nusb_error("open interrupt OUT endpoint", e))?;
                let completion = ep.transfer_blocking(Buffer::from(payload.to_vec()), timeout);
                completion
                    .status
                    .map_err(|e| map_transfer_error("usb write", timeout_ms, e))?;
                Ok(completion.actual_len)
            }
            TransferType::Control => Err(HwError::invalid_input_with_hint(
                format!("endpoint 0x{endpoint_addr:02x} is a control endpoint"),
                "Use `hwctl usb control` for control transfers.",
            )),
            TransferType::Isochronous => Err(HwError::unsupported(
                format!("isochronous USB write on endpoint 0x{endpoint_addr:02x}"),
                Some(
                    "Only bulk and interrupt endpoints are supported for `usb write`.".to_string(),
                ),
            )),
        }
    }

    fn control_transfer(
        &self,
        device_info: &UsbDeviceInfo,
        setup: ControlSetup,
        data_out: Option<&[u8]>,
        read_len: usize,
        timeout: Duration,
    ) -> HwResult<Vec<u8>> {
        let nusb_info = self.find_nusb_device(device_info)?;
        let device = nusb_info
            .open()
            .wait()
            .map_err(|e| map_nusb_error("open USB device", e))?;
        let timeout_ms = timeout.as_millis() as u64;

        let target_iface = if setup.recipient == Recipient::Interface {
            (setup.index & 0xff) as u8
        } else {
            device
                .active_configuration()
                .ok()
                .and_then(|cfg| cfg.interfaces().next().map(|i| i.interface_number()))
                .unwrap_or(0)
        };

        let interface_res = device.claim_interface(target_iface).wait();

        #[cfg(not(target_os = "windows"))]
        if interface_res.is_err() && setup.recipient != Recipient::Interface {
            return execute_device_control(&device, setup, data_out, read_len, timeout, timeout_ms);
        }

        let interface = interface_res.map_err(|e| map_claim_error(target_iface, e))?;

        match setup.direction {
            ControlDirection::In => {
                let length = u16::try_from(read_len).map_err(|_| {
                    HwError::invalid_input(format!(
                        "control IN read_len ({read_len}) exceeds u16::MAX"
                    ))
                })?;
                interface
                    .control_in(
                        ControlIn {
                            control_type: setup.control_type,
                            recipient: setup.recipient,
                            request: setup.request,
                            value: setup.value,
                            index: setup.index,
                            length,
                        },
                        timeout,
                    )
                    .wait()
                    .map_err(|e| map_transfer_error("usb control IN", timeout_ms, e))
            }
            ControlDirection::Out => {
                let data = data_out.unwrap_or(&[]);
                interface
                    .control_out(
                        ControlOut {
                            control_type: setup.control_type,
                            recipient: setup.recipient,
                            request: setup.request,
                            value: setup.value,
                            index: setup.index,
                            data,
                        },
                        timeout,
                    )
                    .wait()
                    .map_err(|e| map_transfer_error("usb control OUT", timeout_ms, e))?;
                Ok(Vec::new())
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn execute_device_control(
    device: &nusb::Device,
    setup: ControlSetup,
    data_out: Option<&[u8]>,
    read_len: usize,
    timeout: Duration,
    timeout_ms: u64,
) -> HwResult<Vec<u8>> {
    match setup.direction {
        ControlDirection::In => {
            let length = u16::try_from(read_len).map_err(|_| {
                HwError::invalid_input(format!(
                    "control IN read_len ({read_len}) exceeds u16::MAX"
                ))
            })?;
            device
                .control_in(
                    ControlIn {
                        control_type: setup.control_type,
                        recipient: setup.recipient,
                        request: setup.request,
                        value: setup.value,
                        index: setup.index,
                        length,
                    },
                    timeout,
                )
                .wait()
                .map_err(|e| map_transfer_error("usb control IN", timeout_ms, e))
        }
        ControlDirection::Out => {
            let data = data_out.unwrap_or(&[]);
            device
                .control_out(
                    ControlOut {
                        control_type: setup.control_type,
                        recipient: setup.recipient,
                        request: setup.request,
                        value: setup.value,
                        index: setup.index,
                        data,
                    },
                    timeout,
                )
                .wait()
                .map_err(|e| map_transfer_error("usb control OUT", timeout_ms, e))?;
            Ok(Vec::new())
        }
    }
}

fn convert_device_info(dev: &nusb::DeviceInfo) -> UsbDeviceInfo {
    let interfaces = dev
        .interfaces()
        .map(|i| UsbClassDescriptor::new(i.class(), i.subclass(), i.protocol()))
        .collect();

    UsbDeviceInfo {
        id: String::new(),
        bus_id: dev.bus_id().to_string(),
        device_address: dev.device_address(),
        vid: dev.vendor_id(),
        pid: dev.product_id(),
        device_class: dev.class(),
        device_subclass: dev.subclass(),
        device_protocol: dev.protocol(),
        class_name: usb_class_name(dev.class()).to_string(),
        manufacturer: dev.manufacturer_string().map(str::to_string),
        product: dev.product_string().map(str::to_string),
        serial_number: dev.serial_number().map(str::to_string),
        speed: dev.speed().map(|s| format_speed(s).to_string()),
        known_vendor: None,
        known_product: None,
        board_hint: None,
        interfaces,
    }
}

fn format_speed(speed: Speed) -> &'static str {
    match speed {
        Speed::Low => "low",
        Speed::Full => "full",
        Speed::High => "high",
        Speed::Super => "super",
        Speed::SuperPlus => "super_plus",
        _ => "unknown",
    }
}

fn format_transfer_type(tt: TransferType) -> &'static str {
    match tt {
        TransferType::Control => "control",
        TransferType::Isochronous => "isochronous",
        TransferType::Bulk => "bulk",
        TransferType::Interrupt => "interrupt",
    }
}

fn find_endpoint_transfer_type(
    interface: &nusb::Interface,
    interface_num: u8,
    endpoint_addr: u8,
) -> HwResult<TransferType> {
    let desc = interface.descriptor().ok_or_else(|| {
        HwError::not_found(format!(
            "interface {interface_num} descriptor is not available in the active configuration"
        ))
    })?;

    desc.endpoints()
        .find(|ep| ep.address() == endpoint_addr)
        .map(|ep| ep.transfer_type())
        .ok_or_else(|| {
            HwError::not_found_with_hint(
                format!("endpoint 0x{endpoint_addr:02x} not found on interface {interface_num}"),
                "Run `hwctl usb info <target>` to inspect available interfaces and endpoints.",
            )
        })
}

/// Maximum USB IN read transfer buffer allocation (64 MiB).
pub const MAX_USB_READ_BYTES: usize = 64 * 1024 * 1024;

/// Round an IN transfer request length up to a nonzero multiple of `max_packet_size`
/// as required by `nusb::Endpoint::submit`, bounded to [`MAX_USB_READ_BYTES`].
pub(crate) fn align_in_length(length: usize, max_packet_size: usize) -> HwResult<usize> {
    if length == 0 {
        return Err(HwError::invalid_input("USB read length must be greater than 0"));
    }
    let mps = max_packet_size.max(1);
    let packets = length.div_ceil(mps);
    let aligned = packets.checked_mul(mps).ok_or_else(|| {
        HwError::invalid_input(format!(
            "requested USB read length ({length}) overflows packet alignment (max_packet_size={mps})"
        ))
    })?;
    if aligned > MAX_USB_READ_BYTES || u32::try_from(aligned).is_err() {
        return Err(HwError::invalid_input(format!(
            "aligned USB read length ({aligned}) exceeds maximum transfer buffer size ({MAX_USB_READ_BYTES} bytes)"
        )));
    }
    Ok(aligned)
}

fn map_nusb_error(action: &str, err: nusb::Error) -> HwError {
    match err.kind() {
        ErrorKind::NotFound => HwError::not_found(format!("failed to {action}: {err}")),
        ErrorKind::Unsupported => HwError::unsupported(
            format!("{action}: {err}"),
            Some(
                "On Windows, raw USB transfers require the WinUSB driver on the target interface."
                    .to_string(),
            ),
        ),
        ErrorKind::PermissionDenied => HwError::backend_with_hint(
            "usb",
            format!("permission denied while trying to {action}: {err}"),
            "Grant user permissions for USB device access (e.g. udev rules on Linux or administrator/WinUSB on Windows).",
        ),
        ErrorKind::Busy => HwError::backend_with_hint(
            "usb",
            format!("device or interface is busy while trying to {action}: {err}"),
            "Close other programs using this USB device or interface and retry.",
        ),
        ErrorKind::Disconnected => {
            HwError::backend("usb", format!("USB device disconnected during {action}: {err}"))
        }
        _ => HwError::backend("usb", format!("failed to {action}: {err}")),
    }
}

fn map_claim_error(interface_num: u8, err: nusb::Error) -> HwError {
    match err.kind() {
        ErrorKind::Unsupported => HwError::backend_with_hint(
            "usb",
            format!("cannot claim USB interface {interface_num}: {err}"),
            "On Windows, raw USB transfers require the WinUSB driver bound to this device or interface (e.g. via WCID or Zadig).",
        ),
        _ => map_nusb_error(&format!("claim USB interface {interface_num}"), err),
    }
}

fn map_transfer_error(operation: &str, timeout_ms: u64, err: TransferError) -> HwError {
    match err {
        TransferError::Cancelled => HwError::timeout(operation, timeout_ms),
        TransferError::InvalidArgument => {
            HwError::invalid_input(format!("{operation} rejected invalid argument: {err}"))
        }
        TransferError::Disconnected => {
            HwError::backend("usb", format!("{operation} failed: device disconnected"))
        }
        TransferError::Stall => HwError::backend_with_hint(
            "usb",
            format!("{operation} failed: endpoint stalled"),
            "The device stalled the request; verify parameters, interface, and endpoint address.",
        ),
        TransferError::Fault | TransferError::Unknown(_) => {
            HwError::backend("usb", format!("{operation} failed: {err}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::align_in_length;
    use hwctl_core::envelope::HwError;

    #[test]
    fn align_in_length_rounds_up_to_packet_multiple() {
        assert_eq!(align_in_length(1, 64).unwrap(), 64);
        assert_eq!(align_in_length(64, 64).unwrap(), 64);
        assert_eq!(align_in_length(65, 64).unwrap(), 128);
        assert_eq!(align_in_length(10, 0).unwrap(), 10);
        assert_eq!(align_in_length(512, 512).unwrap(), 512);
    }

    #[test]
    fn align_in_length_rejects_zero_and_overflow() {
        assert!(matches!(
            align_in_length(0, 64),
            Err(HwError::InvalidInput { .. })
        ));
        assert!(matches!(
            align_in_length(usize::MAX, 64),
            Err(HwError::InvalidInput { .. })
        ));
        assert!(matches!(
            align_in_length(super::MAX_USB_READ_BYTES + 1, 64),
            Err(HwError::InvalidInput { .. })
        ));
        assert_eq!(
            align_in_length(super::MAX_USB_READ_BYTES, 64).unwrap(),
            super::MAX_USB_READ_BYTES
        );
    }
}
