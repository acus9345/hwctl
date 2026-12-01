use std::collections::BTreeMap;
use std::sync::Arc;

use hwctl_core::envelope::HwError;
use hwctl_core::safety::{ApplyMode, UsbClassDescriptor};
use hwctl_core::traits::{
    UsbBackend, UsbConfigurationInfo, UsbControlRequest, UsbEndpointInfo, UsbInterfaceInfo,
    UsbReadRequest, UsbWriteRequest,
};
use hwctl_usb::{
    parse_bm_request_type, ControlDirection, MockUsbDevice, MockUsbTransport, NusbBackend,
};
use nusb::transfer::{ControlType, Recipient};

fn vendor_board_device(bus_id: &str, addr: u8, vid: u16, pid: u16) -> MockUsbDevice {
    let mut dev = MockUsbDevice::new(bus_id, addr, vid, pid, 0x00);
    dev.info.manufacturer = Some("Espressif Systems".to_string());
    dev.info.product = Some("ESP32-S3 DevKit".to_string());
    dev.info.serial_number = Some(format!("SN-{addr:03}"));
    dev.info.interfaces = vec![UsbClassDescriptor::new(0xFF, 0x00, 0x00)];
    dev.configurations = vec![UsbConfigurationInfo {
        configuration_value: 1,
        description: Some("Default Config".to_string()),
        max_power_ma: 500,
        interfaces: vec![
            UsbInterfaceInfo {
                interface_number: 0,
                alternate_setting: 0,
                class: 0x02,
                subclass: 0x02,
                protocol: 0x01,
                class_name: "Communications (CDC)".to_string(),
                description: Some("CDC Control".to_string()),
                endpoints: vec![UsbEndpointInfo {
                    address: 0x83,
                    direction: "in".to_string(),
                    transfer_type: "interrupt".to_string(),
                    max_packet_size: 8,
                    interval: 16,
                }],
            },
            UsbInterfaceInfo {
                interface_number: 1,
                alternate_setting: 0,
                class: 0xFF,
                subclass: 0x00,
                protocol: 0x00,
                class_name: "Vendor Specific".to_string(),
                description: Some("Bulk Data".to_string()),
                endpoints: vec![
                    UsbEndpointInfo {
                        address: 0x81,
                        direction: "in".to_string(),
                        transfer_type: "bulk".to_string(),
                        max_packet_size: 64,
                        interval: 0,
                    },
                    UsbEndpointInfo {
                        address: 0x01,
                        direction: "out".to_string(),
                        transfer_type: "bulk".to_string(),
                        max_packet_size: 64,
                        interval: 0,
                    },
                ],
            },
        ],
    }];
    dev.read_responses
        .insert((1, 0x81), b"TEMP=24.5C\n".to_vec());
    dev.control_in_response = vec![0xDE, 0xAD, 0xBE, 0xEF];
    dev
}

fn hid_keyboard_device(bus_id: &str, addr: u8) -> MockUsbDevice {
    // Composite device: device_class = 0x00, interfaces empty at enumeration,
    // HID class 0x03 only visible inside configuration descriptor (common on Windows).
    let mut dev = MockUsbDevice::new(bus_id, addr, 0x046D, 0xC52B, 0x00);
    dev.info.product = Some("USB Mechanical Keyboard".to_string());
    dev.configurations = vec![UsbConfigurationInfo {
        configuration_value: 1,
        description: None,
        max_power_ma: 100,
        interfaces: vec![UsbInterfaceInfo {
            interface_number: 0,
            alternate_setting: 0,
            class: 0x03,
            subclass: 0x01,
            protocol: 0x01,
            class_name: "HID (Human Interface Device)".to_string(),
            description: Some("Boot Keyboard".to_string()),
            endpoints: vec![UsbEndpointInfo {
                address: 0x81,
                direction: "in".to_string(),
                transfer_type: "interrupt".to_string(),
                max_packet_size: 8,
                interval: 10,
            }],
        }],
    }];
    dev
}

#[test]
fn list_devices_enriches_registry_and_disambiguates_duplicate_vid_pid() {
    let esp32 = vendor_board_device("bus2", 2, 0x303A, 0x1001);
    let mut zebra = MockUsbDevice::new("bus1", 5, 0x0A5F, 0x0164, 0x07);
    zebra.info.product = Some("Zebra ZD421".to_string());

    let mut pico_a = MockUsbDevice::new("bus1", 3, 0x2E8A, 0x000A, 0x02);
    pico_a.info.serial_number = Some("PICO-A".to_string());
    let mut pico_b = MockUsbDevice::new("bus1", 4, 0x2E8A, 0x000A, 0x02);
    pico_b.info.serial_number = Some("PICO-B".to_string());

    let unknown = MockUsbDevice::new("bus2", 1, 0xCAFE, 0xBABE, 0xFF);

    let transport = Arc::new(MockUsbTransport::new(vec![
        esp32, zebra, pico_b, pico_a, unknown,
    ]));
    let backend = NusbBackend::with_transport(transport);

    let devices = backend.list_devices().expect("list_devices succeeds");
    assert_eq!(devices.len(), 5);

    // Deterministically sorted by (bus_id, device_address).
    assert_eq!(devices[0].id, "usb:2e8a:000a@bus1:003");
    assert_eq!(devices[1].id, "usb:2e8a:000a@bus1:004");
    assert_eq!(devices[2].id, "usb:0a5f:0164");
    assert_eq!(devices[3].id, "usb:cafe:babe");
    assert_eq!(devices[4].id, "usb:303a:1001");

    // Registry enrichment verified.
    assert_eq!(devices[0].known_vendor.as_deref(), Some("Raspberry Pi"));
    assert_eq!(devices[0].board_hint.as_deref(), Some("rp2040"));
    assert_eq!(
        devices[2].known_vendor.as_deref(),
        Some("Zebra Technologies")
    );
    assert_eq!(devices[2].class_name, "Printer");
    assert_eq!(devices[3].class_name, "Vendor Specific");
    assert_eq!(devices[3].known_vendor, None);
    assert_eq!(devices[4].known_vendor.as_deref(), Some("Espressif Systems"));
    assert_eq!(devices[4].board_hint.as_deref(), Some("esp32"));
}

#[test]
fn device_info_inspects_full_descriptors_and_resolves_aliases_and_ambiguity() {
    let esp32 = vendor_board_device("bus1", 2, 0x303A, 0x1001);
    let mut pico_a = MockUsbDevice::new("bus1", 3, 0x2E8A, 0x000A, 0x02);
    pico_a.info.serial_number = Some("PICO-SERIAL-1".to_string());
    let mut pico_b = MockUsbDevice::new("bus1", 4, 0x2E8A, 0x000A, 0x02);
    pico_b.info.serial_number = Some("PICO-SERIAL-2".to_string());

    let mut aliases = BTreeMap::new();
    aliases.insert("sensor-board".to_string(), "usb:303a:1001".to_string());

    let transport = Arc::new(MockUsbTransport::new(vec![esp32, pico_a, pico_b]));
    let backend = NusbBackend::with_transport(transport).with_aliases(aliases);

    // Resolve via alias.
    let detail = backend
        .device_info("sensor-board")
        .expect("alias resolves to ESP32");
    assert_eq!(detail.device.id, "usb:303a:1001");
    assert_eq!(detail.configurations.len(), 1);
    assert_eq!(detail.configurations[0].configuration_value, 1);
    assert_eq!(detail.configurations[0].max_power_ma, 500);
    assert_eq!(detail.configurations[0].interfaces.len(), 2);
    assert_eq!(
        detail.configurations[0].interfaces[1].class_name,
        "Vendor Specific"
    );
    assert_eq!(detail.configurations[0].interfaces[1].endpoints.len(), 2);
    assert_eq!(
        detail.configurations[0].interfaces[1].endpoints[0].address,
        0x81
    );
    assert_eq!(
        detail.configurations[0].interfaces[1].endpoints[0].direction,
        "in"
    );
    assert_eq!(
        detail.configurations[0].interfaces[1].endpoints[0].transfer_type,
        "bulk"
    );

    // Ambiguous VID:PID returns AmbiguousDevice with both candidates.
    let err = backend
        .device_info("2e8a:000a")
        .expect_err("duplicate VID:PID should be ambiguous");
    match err {
        HwError::AmbiguousDevice { candidates, .. } => {
            assert_eq!(candidates.len(), 2);
            assert!(candidates.iter().any(|c| c.contains("usb:2e8a:000a@bus1:003")));
            assert!(candidates.iter().any(|c| c.contains("usb:2e8a:000a@bus1:004")));
        }
        other => panic!("expected AmbiguousDevice, got {other:?}"),
    }

    // Disambiguated canonical ID and serial number both resolve cleanly.
    let by_id = backend.device_info("usb:2e8a:000a@bus1:004").unwrap();
    assert_eq!(by_id.device.device_address, 4);
    let by_serial = backend.device_info("PICO-SERIAL-1").unwrap();
    assert_eq!(by_serial.device.device_address, 3);
}

#[test]
fn device_tree_groups_by_bus_and_sorts_by_address() {
    let d1 = vendor_board_device("bus-b", 7, 0x303A, 0x1001);
    let d2 = vendor_board_device("bus-a", 5, 0x2341, 0x0043);
    let d3 = vendor_board_device("bus-a", 2, 0x0483, 0x5740);

    let transport = Arc::new(MockUsbTransport::new(vec![d1, d2, d3]));
    let backend = NusbBackend::with_transport(transport);

    let tree = backend.device_tree().unwrap();
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[0].bus_id, "bus-a");
    assert_eq!(tree[0].devices.len(), 2);
    assert_eq!(tree[0].devices[0].device_address, 2);
    assert_eq!(tree[0].devices[1].device_address, 5);
    assert_eq!(tree[1].bus_id, "bus-b");
    assert_eq!(tree[1].devices.len(), 1);
    assert_eq!(tree[1].devices[0].device_address, 7);
}

#[test]
fn read_endpoint_handles_utf8_binary_truncation_timeout_and_validation() {
    let mut dev = vendor_board_device("bus1", 2, 0x303A, 0x1001);
    dev.read_responses
        .insert((1, 0x82), vec![0x00, 0xFF, 0x01, 0x02]);

    let mut slow_dev = vendor_board_device("bus1", 9, 0x1366, 0x0101);
    slow_dev.simulate_read_timeout = true;

    let transport = Arc::new(MockUsbTransport::new(vec![dev, slow_dev]));
    let backend = NusbBackend::with_transport(transport.clone());

    // Printable UTF-8 read.
    let res = backend
        .read(&UsbReadRequest {
            target: "303a:1001".to_string(),
            interface: 1,
            endpoint: 0x81,
            length: 64,
            timeout_ms: 1000,
        })
        .unwrap();
    assert_eq!(res.target, "usb:303a:1001");
    assert_eq!(res.bytes_read, 11);
    assert_eq!(res.utf8_preview.as_deref(), Some("TEMP=24.5C\n"));
    assert_eq!(res.raw_hex, hex::encode(b"TEMP=24.5C\n"));

    // Binary response truncated to requested length, no utf8_preview.
    let bin = backend
        .read(&UsbReadRequest {
            target: "303a:1001".to_string(),
            interface: 1,
            endpoint: 0x82,
            length: 2,
            timeout_ms: 1000,
        })
        .unwrap();
    assert_eq!(bin.bytes_read, 2);
    assert_eq!(bin.raw_hex, "00ff");
    assert_eq!(bin.utf8_preview, None);

    // Timeout propagates cleanly.
    let err = backend
        .read(&UsbReadRequest {
            target: "1366:0101".to_string(),
            interface: 1,
            endpoint: 0x81,
            length: 16,
            timeout_ms: 250,
        })
        .expect_err("slow device times out");
    assert!(matches!(err, HwError::Timeout { timeout_ms: 250, .. }));

    // Validation failures do not hit transport.
    let before = transport.recorded_reads().len();
    assert!(matches!(
        backend.read(&UsbReadRequest {
            target: "303a:1001".to_string(),
            interface: 1,
            endpoint: 0x01, // OUT endpoint
            length: 16,
            timeout_ms: 1000,
        }),
        Err(HwError::InvalidInput { .. })
    ));
    assert!(matches!(
        backend.read(&UsbReadRequest {
            target: "303a:1001".to_string(),
            interface: 1,
            endpoint: 0x80, // endpoint 0
            length: 16,
            timeout_ms: 1000,
        }),
        Err(HwError::InvalidInput { .. })
    ));
    assert!(matches!(
        backend.read(&UsbReadRequest {
            target: "303a:1001".to_string(),
            interface: 1,
            endpoint: 0x81,
            length: 0,
            timeout_ms: 1000,
        }),
        Err(HwError::InvalidInput { .. })
    ));
    assert!(matches!(
        backend.read(&UsbReadRequest {
            target: "303a:1001".to_string(),
            interface: 1,
            endpoint: 0x81,
            length: 16,
            timeout_ms: 0,
        }),
        Err(HwError::InvalidInput { .. })
    ));
    assert_eq!(transport.recorded_reads().len(), before);
}

#[test]
fn write_dry_run_previews_safely_and_apply_executes() {
    let dev = vendor_board_device("bus1", 2, 0x303A, 0x1001);
    let transport = Arc::new(MockUsbTransport::new(vec![dev]));
    let backend = NusbBackend::with_transport(transport.clone());

    let req = UsbWriteRequest {
        target: "usb:303a:1001".to_string(),
        interface: 1,
        endpoint: 0x01,
        payload: b"PING".to_vec(),
        allow_system_device: false,
        timeout_ms: 2000,
    };

    // Dry-run: previews action and checks, performs ZERO hardware writes.
    let dry = backend.write(&req, ApplyMode::DryRun).unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.bytes_written, 0);
    let preview = dry.preview.expect("dry-run returns ActionPreview");
    assert_eq!(preview.action, "usb.write");
    assert_eq!(preview.bytes_len, Some(4));
    assert_eq!(preview.payload_preview.as_deref(), Some("\"PING\""));
    assert!(preview.safety_checks.iter().all(|c| c.passed));
    assert!(transport.recorded_writes().is_empty());

    // Apply: executes write on transport.
    let applied = backend.write(&req, ApplyMode::Apply).unwrap();
    assert!(!applied.dry_run);
    assert_eq!(applied.bytes_written, 4);
    assert!(applied.preview.is_none());
    let writes = transport.recorded_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].device_id, "usb:303a:1001");
    assert_eq!(writes[0].interface, 1);
    assert_eq!(writes[0].endpoint, 0x01);
    assert_eq!(writes[0].payload, b"PING");
}

#[test]
fn write_blocks_system_classes_and_allows_explicit_override() {
    let hid = hid_keyboard_device("bus1", 2);
    let hub = MockUsbDevice::new("bus1", 3, 0x2109, 0x2817, 0x09);
    let audio = MockUsbDevice::new("bus1", 4, 0x0D8C, 0x0014, 0x01);
    let wireless = MockUsbDevice::new("bus1", 5, 0x8087, 0x0029, 0xE0);

    let mut cdc_ecm = MockUsbDevice::new("bus1", 6, 0x0BDA, 0x8153, 0x00);
    cdc_ecm.info.interfaces = vec![UsbClassDescriptor::new(0x02, 0x06, 0x00)];

    let mut rndis = MockUsbDevice::new("bus1", 7, 0x0525, 0xA4A2, 0x00);
    rndis.info.interfaces = vec![UsbClassDescriptor::new(0xEF, 0x04, 0x01)];

    let mut named_nic = MockUsbDevice::new("bus1", 8, 0x0B95, 0x1790, 0xFF);
    named_nic.info.product = Some("ASIX Gigabit Ethernet Adapter".to_string());

    let transport = Arc::new(MockUsbTransport::new(vec![
        hid, hub, audio, wireless, cdc_ecm, rndis, named_nic,
    ]));
    let backend = NusbBackend::with_transport(transport.clone());

    for target in [
        "046d:c52b",
        "2109:2817",
        "0d8c:0014",
        "8087:0029",
        "0bda:8153",
        "0525:a4a2",
        "0b95:1790",
    ] {
        let req = UsbWriteRequest {
            target: target.to_string(),
            interface: 0,
            endpoint: 0x01,
            payload: vec![0x01],
            allow_system_device: false,
            timeout_ms: 1000,
        };
        assert!(
            matches!(
                backend.write(&req, ApplyMode::DryRun),
                Err(HwError::DeviceBlocked { .. })
            ),
            "expected dry-run write to {target} to be blocked"
        );
        assert!(
            matches!(
                backend.write(&req, ApplyMode::Apply),
                Err(HwError::DeviceBlocked { .. })
            ),
            "expected apply write to {target} to be blocked"
        );
    }
    assert!(transport.recorded_writes().is_empty());

    // Explicit --allow-system-device override permits dry-run & apply on non-ADR-006 device.
    let override_req = UsbWriteRequest {
        target: "046d:c52b".to_string(),
        interface: 0,
        endpoint: 0x01,
        payload: vec![0x42],
        allow_system_device: true,
        timeout_ms: 1000,
    };
    let dry = backend.write(&override_req, ApplyMode::DryRun).unwrap();
    assert!(dry.dry_run);
    assert!(transport.recorded_writes().is_empty());

    let applied = backend.write(&override_req, ApplyMode::Apply).unwrap();
    assert!(!applied.dry_run);
    assert_eq!(applied.bytes_written, 1);
    assert_eq!(transport.recorded_writes().len(), 1);
}

#[test]
fn write_and_control_unconditionally_block_adr006_devices() {
    let mut singbox = MockUsbDevice::new("bus1", 2, 0x1234, 0x0001, 0xFF);
    singbox.info.product = Some("sing-box Virtual Tunnel".to_string());

    let mut wintun_mfg = MockUsbDevice::new("bus1", 3, 0x1234, 0x0002, 0xFF);
    wintun_mfg.info.manufacturer = Some("WireGuard Wintun Driver".to_string());

    let mut tap_iface = MockUsbDevice::new("bus1", 4, 0x1234, 0x0003, 0xFF);
    tap_iface.configurations = vec![UsbConfigurationInfo {
        configuration_value: 1,
        description: None,
        max_power_ma: 100,
        interfaces: vec![UsbInterfaceInfo {
            interface_number: 0,
            alternate_setting: 0,
            class: 0xFF,
            subclass: 0,
            protocol: 0,
            class_name: "Vendor Specific".to_string(),
            description: Some("TAP-Windows Virtual Adapter".to_string()),
            endpoints: vec![],
        }],
    }];

    let transport = Arc::new(MockUsbTransport::new(vec![singbox, wintun_mfg, tap_iface]));
    let backend = NusbBackend::with_transport(transport.clone());

    for target in ["1234:0001", "1234:0002", "1234:0003"] {
        // Blocked even with allow_system_device = true and ApplyMode::Apply!
        let w_err = backend
            .write(
                &UsbWriteRequest {
                    target: target.to_string(),
                    interface: 0,
                    endpoint: 0x01,
                    payload: vec![0xAA],
                    allow_system_device: true,
                    timeout_ms: 1000,
                },
                ApplyMode::Apply,
            )
            .expect_err("ADR-006 device must never be writable");
        assert!(matches!(w_err, HwError::DeviceBlocked { .. }));

        let c_err = backend
            .control(
                &UsbControlRequest {
                    target: target.to_string(),
                    request_type: 0xC0,
                    request: 0x01,
                    value: 0,
                    index: 0,
                    data_out: None,
                    read_len: Some(4),
                    allow_system_device: true,
                    timeout_ms: 1000,
                },
                ApplyMode::Apply,
            )
            .expect_err("ADR-006 device must never accept control transfers");
        assert!(matches!(c_err, HwError::DeviceBlocked { .. }));
    }

    assert!(transport.recorded_writes().is_empty());
    assert!(transport.recorded_controls().is_empty());
}

#[test]
fn control_in_and_out_dry_run_apply_and_validation() {
    let dev = vendor_board_device("bus1", 2, 0x303A, 0x1001);
    let hid = hid_keyboard_device("bus1", 3);
    let transport = Arc::new(MockUsbTransport::new(vec![dev, hid]));
    let backend = NusbBackend::with_transport(transport.clone());

    // Verify bmRequestType decoder.
    assert_eq!(
        parse_bm_request_type(0xC0).unwrap(),
        (ControlDirection::In, ControlType::Vendor, Recipient::Device)
    );
    assert_eq!(
        parse_bm_request_type(0x21).unwrap(),
        (
            ControlDirection::Out,
            ControlType::Class,
            Recipient::Interface
        )
    );
    assert!(matches!(
        parse_bm_request_type(0x60),
        Err(HwError::InvalidInput { .. })
    ));
    assert!(matches!(
        parse_bm_request_type(0x04),
        Err(HwError::InvalidInput { .. })
    ));

    // Control IN dry-run vs apply.
    let in_req = UsbControlRequest {
        target: "303a:1001".to_string(),
        request_type: 0xC0, // Vendor IN Device
        request: 0x10,
        value: 0x0001,
        index: 0x0000,
        data_out: None,
        read_len: Some(4),
        allow_system_device: false,
        timeout_ms: 1500,
    };
    let in_dry = backend.control(&in_req, ApplyMode::DryRun).unwrap();
    assert!(in_dry.dry_run);
    assert_eq!(in_dry.direction, "in");
    assert_eq!(in_dry.bytes_transferred, 0);
    assert!(in_dry.data_in_hex.is_none());
    assert!(in_dry.preview.is_some());
    assert!(transport.recorded_controls().is_empty());

    let in_apply = backend.control(&in_req, ApplyMode::Apply).unwrap();
    assert!(!in_apply.dry_run);
    assert_eq!(in_apply.direction, "in");
    assert_eq!(in_apply.bytes_transferred, 4);
    assert_eq!(in_apply.data_in_hex.as_deref(), Some("deadbeef"));
    assert!(in_apply.preview.is_none());

    // Control OUT dry-run vs apply.
    let out_req = UsbControlRequest {
        target: "303a:1001".to_string(),
        request_type: 0x41, // Vendor OUT Interface
        request: 0x20,
        value: 0x0002,
        index: 0x0001,
        data_out: Some(vec![0xAA, 0xBB]),
        read_len: None,
        allow_system_device: false,
        timeout_ms: 1500,
    };
    let out_dry = backend.control(&out_req, ApplyMode::DryRun).unwrap();
    assert!(out_dry.dry_run);
    assert_eq!(out_dry.direction, "out");
    assert_eq!(
        out_dry.preview.as_ref().unwrap().payload_preview.as_deref(),
        Some("0xaabb")
    );

    let out_apply = backend.control(&out_req, ApplyMode::Apply).unwrap();
    assert!(!out_apply.dry_run);
    assert_eq!(out_apply.direction, "out");
    assert_eq!(out_apply.bytes_transferred, 2);
    assert!(out_apply.data_in_hex.is_none());
    assert_eq!(transport.recorded_controls().len(), 2);

    // Control on blocked HID device fails.
    assert!(matches!(
        backend.control(
            &UsbControlRequest {
                target: "046d:c52b".to_string(),
                request_type: 0xC0,
                request: 0x01,
                value: 0,
                index: 0,
                data_out: None,
                read_len: Some(4),
                allow_system_device: false,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::DeviceBlocked { .. })
    ));

    // Invalid direction/payload combinations rejected.
    assert!(matches!(
        backend.control(
            &UsbControlRequest {
                target: "303a:1001".to_string(),
                request_type: 0xC0, // IN
                request: 0x01,
                value: 0,
                index: 0,
                data_out: Some(vec![0x01]),
                read_len: Some(4),
                allow_system_device: false,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::InvalidInput { .. })
    ));
    assert!(matches!(
        backend.control(
            &UsbControlRequest {
                target: "303a:1001".to_string(),
                request_type: 0x40, // OUT
                request: 0x01,
                value: 0,
                index: 0,
                data_out: None,
                read_len: Some(8),
                allow_system_device: false,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::InvalidInput { .. })
    ));
}

#[test]
fn usb_safety_fail_closed_adr006_read_network_strings_and_override_detail() {
    // 1. Class 0x00 with no enumerated interfaces fails closed unless --allow-system-device
    let mut mystery = MockUsbDevice::new("bus1", 2, 0x1234, 0x5678, 0x00);
    mystery.info.manufacturer = Some("Acme".to_string());
    mystery.info.product = Some("Opaque Device".to_string());

    // 2. Vendor-class device with network keyword only in manufacturer string
    let mut vendor_nic = MockUsbDevice::new("bus1", 3, 0x0BDA, 0x8153, 0xFF);
    vendor_nic.info.manufacturer = Some("Realtek Ethernet NIC".to_string());
    vendor_nic.info.product = Some("USB 3.0 Adapter".to_string());

    // 3. ADR-006 protected tunnel adapter (must be blocked on read too!)
    let mut tunnel = MockUsbDevice::new("bus1", 4, 0x9999, 0x0001, 0xFF);
    tunnel.info.manufacturer = Some("Proxy".to_string());
    tunnel.info.product = Some("sing-box WinTUN".to_string());

    // 4. Composite HID device (0x00 device class, 0x03 HID interface)
    let mut hid_mouse = MockUsbDevice::new("bus1", 5, 0x17EF, 0x6187, 0x00);
    hid_mouse.info.manufacturer = Some("Lenovo".to_string());
    hid_mouse.info.product = Some("Gaming Mouse".to_string());
    hid_mouse.info.interfaces = vec![UsbClassDescriptor::new(0x03, 0x01, 0x02)];

    let transport = Arc::new(MockUsbTransport::new(vec![
        mystery, vendor_nic, tunnel, hid_mouse,
    ]));
    let backend = NusbBackend::with_transport(transport);

    // Fail-closed on class 0x00 + empty interfaces
    assert!(matches!(
        backend.write(
            &UsbWriteRequest {
                target: "1234:5678".to_string(),
                interface: 0,
                endpoint: 0x01,
                payload: vec![1],
                allow_system_device: false,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::DeviceBlocked { .. })
    ));

    // Full-string network keyword check catches manufacturer string on class 0xFF
    assert!(matches!(
        backend.write(
            &UsbWriteRequest {
                target: "0bda:8153".to_string(),
                interface: 0,
                endpoint: 0x01,
                payload: vec![1],
                allow_system_device: false,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun
        ),
        Err(HwError::DeviceBlocked { .. })
    ));

    // ADR-006 unconditionally blocks usb read as well
    assert!(matches!(
        backend.read(&UsbReadRequest {
            target: "9999:0001".to_string(),
            interface: 0,
            endpoint: 0x81,
            length: 16,
            timeout_ms: 1000,
        }),
        Err(HwError::DeviceBlocked { .. })
    ));

    // --allow-system-device dry-run preview reports the overridden HID interface class
    let res = backend
        .write(
            &UsbWriteRequest {
                target: "17ef:6187".to_string(),
                interface: 0,
                endpoint: 0x01,
                payload: vec![1],
                allow_system_device: true,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun,
        )
        .expect("allow_system_device dry-run should succeed on HID");
    let preview = res.preview.expect("dry-run preview expected");
    let policy_check = preview
        .safety_checks
        .iter()
        .find(|c| c.name == "usb_class_policy")
        .expect("usb_class_policy check expected");
    assert!(
        policy_check.detail.contains("0x03") && policy_check.detail.contains("HID"),
        "expected overridden HID interface class in detail, got: {}",
        policy_check.detail
    );
}

#[test]
fn live_readonly_enumeration_and_tree_smoke_test() {
    // Strictly read-only live smoke test: enumerates USB buses/devices and inspects
    // descriptors without ever claiming interfaces or issuing writes/control transfers.
    let backend = NusbBackend::new();
    let devices = match backend.list_devices() {
        Ok(devices) => devices,
        Err(HwError::Backend { subsystem, .. }) if subsystem == "usb" => return,
        Err(HwError::Unsupported { .. }) => return,
        Err(other) => panic!("unexpected error from live usb list_devices smoke test: {other:?}"),
    };
    let tree = match backend.device_tree() {
        Ok(tree) => tree,
        Err(HwError::Backend { subsystem, .. }) if subsystem == "usb" => return,
        Err(HwError::Unsupported { .. }) => return,
        Err(other) => panic!("unexpected error from live usb device_tree smoke test: {other:?}"),
    };

    let tree_count: usize = tree.iter().map(|b| b.devices.len()).sum();
    assert_eq!(tree_count, devices.len());

    for dev in &devices {
        assert!(dev.id.starts_with("usb:"), "unexpected id: {}", dev.id);
        assert!(!dev.class_name.is_empty(), "class_name must be populated");
    }

    if let Some(first) = devices.first() {
        match backend.device_info(&first.id) {
            Ok(detail) => {
                assert_eq!(detail.device.id, first.id);
                assert_eq!(detail.device.vid, first.vid);
                assert_eq!(detail.device.pid, first.pid);
            }
            Err(HwError::NotFound { .. }) | Err(HwError::Unsupported { .. }) => {}
            Err(HwError::Backend { subsystem, .. }) if subsystem == "usb" => {}
            Err(other) => {
                panic!("unexpected error from live usb device_info smoke test: {other:?}")
            }
        }
    }
}
