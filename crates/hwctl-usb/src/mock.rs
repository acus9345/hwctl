//! Deterministic in-memory mock USB transport for unit and integration tests.
//!
//! Guarantees zero physical hardware writes during automated test suites while
//! exercising the full [`crate::NusbBackend`] logic (canonical IDs, registry
//! enrichment, bus topology, selector resolution, safety policy enforcement,
//! dry-run previews, and transfer validation).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::traits::{UsbConfigurationInfo, UsbDeviceDetail, UsbDeviceInfo};

use crate::backend::{ControlSetup, UsbTransport};

/// Recorded endpoint read invocation on [`MockUsbTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockReadCall {
    pub device_id: String,
    pub interface: u8,
    pub endpoint: u8,
    pub length: usize,
    pub timeout_ms: u64,
}

/// Recorded endpoint write invocation on [`MockUsbTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockWriteCall {
    pub device_id: String,
    pub interface: u8,
    pub endpoint: u8,
    pub payload: Vec<u8>,
    pub timeout_ms: u64,
}

/// Recorded control transfer invocation on [`MockUsbTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockControlCall {
    pub device_id: String,
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub data_out: Option<Vec<u8>>,
    pub read_len: usize,
    pub timeout_ms: u64,
}

/// Simulated USB device definition for [`MockUsbTransport`].
#[derive(Debug, Clone)]
pub struct MockUsbDevice {
    pub info: UsbDeviceInfo,
    pub configurations: Vec<UsbConfigurationInfo>,
    /// Canned responses returned by `read_endpoint` keyed by `(interface, endpoint)`.
    pub read_responses: BTreeMap<(u8, u8), Vec<u8>>,
    /// Canned response returned by `control_transfer` for IN requests.
    pub control_in_response: Vec<u8>,
    /// When set, `read_endpoint` simulates a timeout error.
    pub simulate_read_timeout: bool,
}

impl MockUsbDevice {
    /// Construct a minimal mock USB device with sensible defaults.
    pub fn new(
        bus_id: impl Into<String>,
        device_address: u8,
        vid: u16,
        pid: u16,
        device_class: u8,
    ) -> Self {
        Self {
            info: UsbDeviceInfo {
                id: String::new(),
                bus_id: bus_id.into(),
                device_address,
                vid,
                pid,
                device_class,
                device_subclass: 0,
                device_protocol: 0,
                class_name: String::new(),
                manufacturer: None,
                product: None,
                serial_number: None,
                speed: Some("full".to_string()),
                known_vendor: None,
                known_product: None,
                board_hint: None,
                interfaces: Vec::new(),
            },
            configurations: Vec::new(),
            read_responses: BTreeMap::new(),
            control_in_response: Vec::new(),
            simulate_read_timeout: false,
        }
    }
}

/// Thread-safe in-memory [`UsbTransport`] that records every executed transfer.
#[derive(Debug, Default)]
pub struct MockUsbTransport {
    devices: Mutex<Vec<MockUsbDevice>>,
    reads: Mutex<Vec<MockReadCall>>,
    writes: Mutex<Vec<MockWriteCall>>,
    controls: Mutex<Vec<MockControlCall>>,
}

impl MockUsbTransport {
    pub fn new(devices: Vec<MockUsbDevice>) -> Self {
        Self {
            devices: Mutex::new(devices),
            reads: Mutex::new(Vec::new()),
            writes: Mutex::new(Vec::new()),
            controls: Mutex::new(Vec::new()),
        }
    }

    pub fn recorded_reads(&self) -> Vec<MockReadCall> {
        self.reads.lock().unwrap().clone()
    }

    pub fn recorded_writes(&self) -> Vec<MockWriteCall> {
        self.writes.lock().unwrap().clone()
    }

    pub fn recorded_controls(&self) -> Vec<MockControlCall> {
        self.controls.lock().unwrap().clone()
    }

    fn find_device(&self, target: &UsbDeviceInfo) -> HwResult<MockUsbDevice> {
        let devices = self.devices.lock().unwrap();
        devices
            .iter()
            .find(|d| {
                d.info.bus_id == target.bus_id
                    && d.info.device_address == target.device_address
                    && d.info.vid == target.vid
                    && d.info.pid == target.pid
            })
            .cloned()
            .ok_or_else(|| HwError::not_found(format!("mock USB device '{}' not found", target.id)))
    }
}

impl UsbTransport for MockUsbTransport {
    fn list_raw_devices(&self) -> HwResult<Vec<UsbDeviceInfo>> {
        let devices = self.devices.lock().unwrap();
        Ok(devices.iter().map(|d| d.info.clone()).collect())
    }

    fn inspect_device(&self, device: &UsbDeviceInfo) -> HwResult<UsbDeviceDetail> {
        let mock = self.find_device(device)?;
        let mut info = mock.info;
        info.id = device.id.clone();
        Ok(UsbDeviceDetail {
            device: info,
            configurations: mock.configurations,
        })
    }

    fn read_endpoint(
        &self,
        device: &UsbDeviceInfo,
        interface: u8,
        endpoint: u8,
        length: usize,
        timeout: Duration,
    ) -> HwResult<Vec<u8>> {
        let mock = self.find_device(device)?;
        self.reads.lock().unwrap().push(MockReadCall {
            device_id: device.id.clone(),
            interface,
            endpoint,
            length,
            timeout_ms: timeout.as_millis() as u64,
        });

        if mock.simulate_read_timeout {
            return Err(HwError::timeout("usb read", timeout.as_millis() as u64));
        }

        let data = mock
            .read_responses
            .get(&(interface, endpoint))
            .cloned()
            .ok_or_else(|| {
                HwError::not_found(format!(
                    "no mock endpoint 0x{endpoint:02x} configured on interface {interface}"
                ))
            })?;
        Ok(data)
    }

    fn write_endpoint(
        &self,
        device: &UsbDeviceInfo,
        interface: u8,
        endpoint: u8,
        payload: &[u8],
        timeout: Duration,
    ) -> HwResult<usize> {
        let _mock = self.find_device(device)?;
        self.writes.lock().unwrap().push(MockWriteCall {
            device_id: device.id.clone(),
            interface,
            endpoint,
            payload: payload.to_vec(),
            timeout_ms: timeout.as_millis() as u64,
        });
        Ok(payload.len())
    }

    fn control_transfer(
        &self,
        device: &UsbDeviceInfo,
        setup: ControlSetup,
        data_out: Option<&[u8]>,
        read_len: usize,
        timeout: Duration,
    ) -> HwResult<Vec<u8>> {
        let mock = self.find_device(device)?;
        self.controls.lock().unwrap().push(MockControlCall {
            device_id: device.id.clone(),
            request_type: setup.request_type_raw,
            request: setup.request,
            value: setup.value,
            index: setup.index,
            data_out: data_out.map(|d| d.to_vec()),
            read_len,
            timeout_ms: timeout.as_millis() as u64,
        });

        if read_len > 0 {
            let mut resp = mock.control_in_response;
            resp.truncate(read_len);
            Ok(resp)
        } else {
            Ok(Vec::new())
        }
    }
}
