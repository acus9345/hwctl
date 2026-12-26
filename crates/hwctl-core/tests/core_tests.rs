use std::collections::BTreeMap;
use std::str::FromStr;

use hwctl_core::config::HwConfig;
use hwctl_core::device::{
    expand_alias, parse_vid_pid, resolve_device, resolve_device_for_kind, DeviceKind,
    DeviceSelector, DeviceSummary,
};
use hwctl_core::envelope::{exit_codes, Envelope, HwError, ENVELOPE_VERSION};
use hwctl_core::registry::{
    bluetooth_base_uuid, decode_gatt_value, known_usb_devices, lookup_gatt_characteristic,
    lookup_gatt_service, lookup_usb_device, lookup_usb_vendor, resolve_gatt_uuid,
    UsbDeviceCategory, NORDIC_UART_TX_UUID,
};
use hwctl_core::safety::{
    decode_base64_bytes, decode_hex_bytes, format_payload_preview, usb_class_name,
    validate_timeout_ms, ActionPreview, ApplyMode, SafetyCheck, UsbClassDescriptor,
    UsbSafetyPolicy, MAX_TIMEOUT_MS,
};
use hwctl_core::sensor::{parse_sensor_payload, ParseMode};
use hwctl_core::traits::{
    BleDeviceInfo, BoardFamily, FlashToolKind, NewlineMode, PrinterInfo, PrinterLanguage,
    SerialPortInfo, SerialPortKind, SerialResetMode, UsbDeviceInfo,
};
use serde_json::json;

// ============================================================================
// Envelope & Error Tests
// ============================================================================

#[test]
fn envelope_ok_and_dry_run_serialization() {
    let env = Envelope::ok("serial.read", json!({ "bytes": 12 }))
        .with_warning("partial line trimmed");
    let val = serde_json::to_value(&env).unwrap();

    assert_eq!(val["v"], ENVELOPE_VERSION);
    assert_eq!(val["ok"], true);
    assert_eq!(val["command"], "serial.read");
    assert_eq!(val["dry_run"], false);
    assert_eq!(val["data"]["bytes"], 12);
    assert!(val.get("error").is_none());
    assert_eq!(val["warnings"], json!(["partial line trimmed"]));

    let dry = Envelope::dry_run(
        "printer.label",
        ActionPreview::new("printer.label", "file://out.zpl", "Write ZPL label")
            .with_bytes_len(64)
            .with_check(SafetyCheck::pass("transport", "local file sink")),
    );
    let dry_val = serde_json::to_value(&dry).unwrap();
    assert_eq!(dry_val["ok"], true);
    assert_eq!(dry_val["dry_run"], true);
    assert_eq!(dry_val["warnings"], json!([]));
    assert_eq!(dry_val["data"]["bytes_len"], 64);
}

#[test]
fn envelope_error_and_exit_codes() {
    let cases = [
        (
            HwError::invalid_input("bad arg"),
            "INVALID_INPUT",
            exit_codes::INVALID_INPUT,
        ),
        (
            HwError::not_found("missing"),
            "NOT_FOUND",
            exit_codes::NOT_FOUND,
        ),
        (
            HwError::ambiguous("esp", vec!["serial:COM3".into(), "serial:COM4".into()]),
            "AMBIGUOUS_DEVICE",
            exit_codes::AMBIGUOUS_DEVICE,
        ),
        (
            HwError::device_blocked("usb:046d:c52b", "HID input", None),
            "DEVICE_BLOCKED",
            exit_codes::DEVICE_BLOCKED,
        ),
        (
            HwError::apply_required("serial.flash"),
            "APPLY_REQUIRED",
            exit_codes::APPLY_REQUIRED,
        ),
        (
            HwError::timeout("serial.read", 5000),
            "TIMEOUT",
            exit_codes::TIMEOUT,
        ),
        (
            HwError::unsupported("raw hid", None),
            "UNSUPPORTED",
            exit_codes::UNSUPPORTED,
        ),
        (HwError::io("broken pipe"), "IO_ERROR", exit_codes::IO_ERROR),
        (
            HwError::backend("ble", "adapter powered off"),
            "BACKEND_ERROR",
            exit_codes::BACKEND_ERROR,
        ),
    ];

    for (err, expected_code, expected_exit) in cases {
        assert_eq!(err.code(), expected_code);
        assert_eq!(err.exit_code(), expected_exit);
        assert_ne!(err.exit_code(), 0);

        let env = Envelope::<()>::error("test.cmd", &err);
        let val = serde_json::to_value(&env).unwrap();
        assert_eq!(val["ok"], false);
        assert!(val.get("data").is_none());
        assert_eq!(val["error"]["code"], expected_code);
    }

    let ambig = HwError::ambiguous("esp", vec!["serial:COM3".into(), "serial:COM4".into()]);
    let body = ambig.to_error_body();
    assert_eq!(body.candidates, vec!["serial:COM3", "serial:COM4"]);
    assert!(body.hint.is_some());
}

// ============================================================================
// Device Selector & Resolution Tests
// ============================================================================

fn sample_devices() -> Vec<DeviceSummary> {
    vec![
        DeviceSummary {
            id: DeviceSummary::canonical_id(DeviceKind::Serial, "COM3"),
            kind: DeviceKind::Serial,
            name: "ESP32-S3 USB JTAG/Serial".into(),
            vendor_id: Some(0x303A),
            product_id: Some(0x1001),
            serial_number: Some("ESP-001".into()),
            manufacturer: Some("Espressif Systems".into()),
            address: Some("COM3".into()),
            board_hint: Some("esp32".into()),
            metadata: BTreeMap::new(),
        },
        DeviceSummary {
            id: DeviceSummary::canonical_id(DeviceKind::Serial, "COM7"),
            kind: DeviceKind::Serial,
            name: "ESP32 DevKit CP2102".into(),
            vendor_id: Some(0x10C4),
            product_id: Some(0xEA60),
            serial_number: Some("CP-002".into()),
            manufacturer: Some("Silicon Labs".into()),
            address: Some("COM7".into()),
            board_hint: Some("esp32".into()),
            metadata: BTreeMap::new(),
        },
        DeviceSummary {
            id: DeviceSummary::canonical_id(DeviceKind::Usb, "303A:1001"),
            kind: DeviceKind::Usb,
            name: "ESP32 USB JTAG/Serial Debug Unit".into(),
            vendor_id: Some(0x303A),
            product_id: Some(0x1001),
            serial_number: Some("ESP-001".into()),
            manufacturer: Some("Espressif Systems".into()),
            address: Some("bus1:004".into()),
            board_hint: Some("esp32".into()),
            metadata: BTreeMap::new(),
        },
        DeviceSummary {
            id: DeviceSummary::canonical_id(DeviceKind::Ble, "AA:BB:CC:DD:EE:FF"),
            kind: DeviceKind::Ble,
            name: "EnvSensor-LivingRoom".into(),
            vendor_id: None,
            product_id: None,
            serial_number: None,
            manufacturer: None,
            address: Some("aa:bb:cc:dd:ee:ff".into()),
            board_hint: None,
            metadata: BTreeMap::new(),
        },
        DeviceSummary {
            id: DeviceSummary::canonical_id(DeviceKind::Printer, "Microsoft Print to PDF"),
            kind: DeviceKind::Printer,
            name: "Microsoft Print to PDF".into(),
            vendor_id: None,
            product_id: None,
            serial_number: None,
            manufacturer: None,
            address: Some("PORTPROMPT:".into()),
            board_hint: None,
            metadata: BTreeMap::new(),
        },
    ]
}

#[test]
fn device_selector_parsing_handles_kinds_macs_and_vid_pid() {
    let s1 = DeviceSelector::parse("serial:COM3");
    assert_eq!(s1.kind_filter, Some(DeviceKind::Serial));
    assert_eq!(s1.query, "COM3");
    assert_eq!(s1.vid_pid, None);

    let s2 = DeviceSelector::parse("usb:0x303A:0x1001");
    assert_eq!(s2.kind_filter, Some(DeviceKind::Usb));
    assert_eq!(s2.vid_pid, Some((0x303A, 0x1001)));

    let s3 = DeviceSelector::parse("aa:bb:cc:dd:ee:ff");
    assert_eq!(s3.kind_filter, None);
    assert_eq!(s3.vid_pid, None);
    assert_eq!(s3.query, "aa:bb:cc:dd:ee:ff");

    assert_eq!(parse_vid_pid("2341:0043"), Some((0x2341, 0x0043)));
    assert_eq!(parse_vid_pid("aa:bb:cc:dd:ee:ff"), None);
}

#[test]
fn device_resolution_exact_alias_vid_pid_substring_and_ambiguity() {
    let devices = sample_devices();
    let mut aliases = BTreeMap::new();
    aliases.insert("devkit".into(), "serial:COM7".into());
    aliases.insert("sensor".into(), "ble:aa:bb:cc:dd:ee:ff".into());
    aliases.insert("chained".into(), "devkit".into());

    // Exact canonical ID
    let d = resolve_device("serial:COM3", &devices, &aliases).unwrap();
    assert_eq!(d.id, "serial:COM3");

    // Alias + chained alias
    let d = resolve_device("devkit", &devices, &aliases).unwrap();
    assert_eq!(d.id, "serial:COM7");
    let d = resolve_device("chained", &devices, &aliases).unwrap();
    assert_eq!(d.id, "serial:COM7");
    let d = resolve_device("SENSOR", &devices, &aliases).unwrap();
    assert_eq!(d.id, "ble:aa:bb:cc:dd:ee:ff");

    // VID:PID constrained by kind
    let d = resolve_device("usb:303a:1001", &devices, &aliases).unwrap();
    assert_eq!(d.id, "usb:303a:1001");
    let d = resolve_device_for_kind("303a:1001", DeviceKind::Serial, &devices, &aliases).unwrap();
    assert_eq!(d.id, "serial:COM3");

    // Unique substring match
    let d = resolve_device("livingroom", &devices, &aliases).unwrap();
    assert_eq!(d.id, "ble:aa:bb:cc:dd:ee:ff");
    let d = resolve_device("Print to PDF", &devices, &aliases).unwrap();
    assert_eq!(d.id, "printer:Microsoft Print to PDF");

    // Ambiguous match across multiple ESP32 devices
    let err = resolve_device("esp32", &devices, &aliases).unwrap_err();
    assert_eq!(err.code(), "AMBIGUOUS_DEVICE");
    assert_eq!(err.to_error_body().candidates.len(), 3);

    // Kind mismatch returns INVALID_INPUT
    let err = resolve_device_for_kind("serial:COM3", DeviceKind::Usb, &devices, &aliases)
        .unwrap_err();
    assert_eq!(err.code(), "INVALID_INPUT");

    // Not found
    let err = resolve_device("nonexistent-board", &devices, &aliases).unwrap_err();
    assert_eq!(err.code(), "NOT_FOUND");
}

#[test]
fn alias_cycle_detection() {
    let mut aliases = BTreeMap::new();
    aliases.insert("a".into(), "b".into());
    aliases.insert("b".into(), "a".into());

    let err = expand_alias("a", &aliases).unwrap_err();
    assert_eq!(err.code(), "INVALID_INPUT");
}

#[test]
fn empty_alias_target_and_bare_kind_selectors_return_invalid_input() {
    let devices = sample_devices();
    let mut aliases = BTreeMap::new();
    aliases.insert("blank".into(), "   ".into());
    aliases.insert("bare_kind".into(), "serial:".into());

    let err = expand_alias("blank", &aliases).unwrap_err();
    assert_eq!(err.code(), "INVALID_INPUT");

    let err = expand_alias("BLANK", &aliases).unwrap_err();
    assert_eq!(err.code(), "INVALID_INPUT");

    for bad_selector in ["serial:", "serial:   ", "usb:", "BLE:", "printer:", "blank", "bare_kind"] {
        let err = resolve_device(bad_selector, &devices, &aliases).unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT", "selector: {bad_selector}");
    }
}

// ============================================================================
// Safety Policy & Apply Gate Tests
// ============================================================================

#[test]
fn apply_mode_defaults_to_dry_run_and_accepts_confirm_alias() {
    assert_eq!(ApplyMode::default(), ApplyMode::DryRun);
    assert!(ApplyMode::DryRun.is_dry_run());
    assert!(ApplyMode::from_flags(false, false).is_dry_run());
    assert!(ApplyMode::from_flags(true, false).is_apply());
    assert!(ApplyMode::from_flags(false, true).is_apply());

    let err = ApplyMode::DryRun.require_apply("serial.write").unwrap_err();
    assert_eq!(err.code(), "APPLY_REQUIRED");
    assert!(ApplyMode::Apply.require_apply("serial.write").is_ok());
}

#[test]
fn usb_safety_policy_blocks_system_classes_and_allows_dev_boards() {
    let strict = UsbSafetyPolicy::new(false);
    let permissive = UsbSafetyPolicy::new(true);

    // HID keyboard/mouse blocked by default
    let hid = [UsbClassDescriptor::new(0x03, 0x01, 0x01)];
    let iface_defined = UsbClassDescriptor::new(0x00, 0x00, 0x00);
    let err = strict
        .check_device("usb:046d:c52b", iface_defined, &hid, Some("USB Keyboard"))
        .unwrap_err();
    assert_eq!(err.code(), "DEVICE_BLOCKED");
    assert!(permissive
        .check_device("usb:046d:c52b", iface_defined, &hid, Some("USB Keyboard"))
        .is_ok());

    // Hub, Audio, Wireless/Network, CDC-ECM, RNDIS blocked by default
    assert_eq!(
        strict
            .check_device(
                "usb:hub",
                UsbClassDescriptor::new(0x09, 0x00, 0x00),
                &[],
                Some("USB 3.0 Hub")
            )
            .unwrap_err()
            .code(),
        "DEVICE_BLOCKED"
    );
    assert_eq!(
        strict
            .check_device(
                "usb:audio",
                iface_defined,
                &[UsbClassDescriptor::new(0x01, 0x01, 0x00)],
                Some("USB Headset")
            )
            .unwrap_err()
            .code(),
        "DEVICE_BLOCKED"
    );
    assert_eq!(
        strict
            .check_device(
                "usb:bt",
                UsbClassDescriptor::new(0xE0, 0x01, 0x01),
                &[UsbClassDescriptor::new(0xE0, 0x01, 0x01)],
                Some("Bluetooth Radio")
            )
            .unwrap_err()
            .code(),
        "DEVICE_BLOCKED"
    );
    assert_eq!(
        strict
            .check_device(
                "usb:ecm",
                iface_defined,
                &[UsbClassDescriptor::new(0x02, 0x06, 0x00)],
                Some("USB-C Dongle")
            )
            .unwrap_err()
            .code(),
        "DEVICE_BLOCKED"
    );
    assert_eq!(
        strict
            .check_device(
                "usb:rndis",
                UsbClassDescriptor::new(0xEF, 0x04, 0x01),
                &[],
                Some("RNDIS Gadget")
            )
            .unwrap_err()
            .code(),
        "DEVICE_BLOCKED"
    );

    // CDC-ACM serial (0x02/0x02) and Vendor-Specific (0xFF) dev boards are allowed
    let esp32_ifaces = [
        UsbClassDescriptor::new(0x02, 0x02, 0x01),
        UsbClassDescriptor::new(0x0A, 0x00, 0x00),
        UsbClassDescriptor::new(0xFF, 0x00, 0x01),
    ];
    assert!(strict
        .check_device(
            "usb:303a:1001",
            UsbClassDescriptor::new(0xEF, 0x02, 0x01),
            &esp32_ifaces,
            Some("ESP32 JTAG")
        )
        .is_ok());

    // Protected tunnel adapters (ADR-006) are ALWAYS blocked even with --allow-system-device
    let err = permissive
        .check_device(
            "usb:tun",
            UsbClassDescriptor::new(0xFF, 0x00, 0x00),
            &[],
            Some("sing-box WinTUN Adapter"),
        )
        .unwrap_err();
    assert_eq!(err.code(), "DEVICE_BLOCKED");

    // Interface-defined class 0x00 with empty interface descriptors fails closed by default
    let err = strict
        .check_device("usb:unknown", iface_defined, &[], Some("Mystery Device"))
        .unwrap_err();
    assert_eq!(err.code(), "DEVICE_BLOCKED");
    assert!(permissive
        .check_device("usb:unknown", iface_defined, &[], Some("Mystery Device"))
        .is_ok());

    // Multi-string network keyword helper catches manufacturer/description keywords
    let err = strict
        .check_network_adapter_names("usb:nic", &["Generic USB", "Realtek Ethernet Controller"])
        .unwrap_err();
    assert_eq!(err.code(), "DEVICE_BLOCKED");
    assert!(permissive
        .check_network_adapter_names("usb:nic", &["Generic USB", "Realtek Ethernet Controller"])
        .is_ok());

    assert_eq!(usb_class_name(0x03), "HID (Human Interface Device)");
    assert_eq!(usb_class_name(0x07), "Printer");
}

#[test]
fn timeout_and_payload_helpers() {
    assert!(validate_timeout_ms(0).is_err());
    assert!(validate_timeout_ms(MAX_TIMEOUT_MS + 1).is_err());
    assert_eq!(validate_timeout_ms(2500).unwrap().as_millis(), 2500);

    assert_eq!(decode_hex_bytes("0xDE 0xAD:BE-EF").unwrap(), vec![0xDE, 0xAD, 0xBE, 0xEF]);
    assert_eq!(decode_hex_bytes("0x1 0x2,0xA 0xFF").unwrap(), vec![0x01, 0x02, 0x0A, 0xFF]);
    assert_eq!(decode_hex_bytes("dead beef").unwrap(), vec![0xDE, 0xAD, 0xBE, 0xEF]);
    for ambiguous in ["1 2", "de a d", "0xABC 0xD", "é0"] {
        assert!(decode_hex_bytes(ambiguous).is_err(), "{ambiguous}");
    }
    assert!(decode_hex_bytes("abc").is_err());
    assert!(decode_hex_bytes("0x").is_err());

    assert_eq!(decode_base64_bytes("aGVsbG8=").unwrap(), b"hello");
    assert!(decode_base64_bytes("not@valid@b64!").is_err());

    assert_eq!(format_payload_preview(b"", 16), "<empty>");
    assert_eq!(format_payload_preview(b"AT+GMR\r\n", 32), "\"AT+GMR\\r\\n\"");
    assert_eq!(format_payload_preview(&[0x00, 0xFF, 0x10], 2), "0x00ff... (+1 bytes)");
}

// ============================================================================
// Sensor Parser Tests
// ============================================================================

#[test]
fn sensor_parser_json_single_and_ndjson() {
    let single = parse_sensor_payload(br#"{"temp": 24.5, "ok": true}"#, ParseMode::Auto).unwrap();
    assert_eq!(single.detected_mode, ParseMode::Json);
    assert_eq!(single.readings.len(), 1);
    assert_eq!(single.readings[0].fields["temp"], json!(24.5));
    assert_eq!(single.readings[0].fields["ok"], json!(true));

    let ndjson = b"{\"t\": 21.1}\n{\"t\": 21.4}\n";
    let parsed = parse_sensor_payload(ndjson, ParseMode::Auto).unwrap();
    assert_eq!(parsed.detected_mode, ParseMode::Json);
    assert_eq!(parsed.readings.len(), 2);
    assert_eq!(parsed.readings[1].line, Some(2));
    assert_eq!(parsed.readings[1].fields["t"], json!(21.4));

    assert!(parse_sensor_payload(b"not json", ParseMode::Json).is_err());
}

#[test]
fn sensor_parser_kv_formats() {
    let payload = b"temp=23.5 hum=61.2 status=\"ready\" ok=true\ntemp: 24.0, hum: 60.0\n";
    let parsed = parse_sensor_payload(payload, ParseMode::Auto).unwrap();
    assert_eq!(parsed.detected_mode, ParseMode::Kv);
    assert_eq!(parsed.readings.len(), 2);
    assert_eq!(parsed.readings[0].fields["temp"], json!(23.5));
    assert_eq!(parsed.readings[0].fields["status"], json!("ready"));
    assert_eq!(parsed.readings[0].fields["ok"], json!(true));
    assert_eq!(parsed.readings[1].fields["hum"], json!(60.0));
}

#[test]
fn sensor_parser_csv_with_and_without_headers() {
    let with_header = b"timestamp,temp_c,label\n100,22.4,\"room, north\"\n200,22.8,hall\n";
    let parsed = parse_sensor_payload(with_header, ParseMode::Auto).unwrap();
    assert_eq!(parsed.detected_mode, ParseMode::Csv);
    assert_eq!(parsed.readings.len(), 2);
    assert_eq!(parsed.readings[0].fields["timestamp"], json!(100));
    assert_eq!(parsed.readings[0].fields["temp_c"], json!(22.4));
    assert_eq!(parsed.readings[0].fields["label"], json!("room, north"));

    let headerless = b"10,20.5,true\n11,21.0,false\n";
    let parsed2 = parse_sensor_payload(headerless, ParseMode::Csv).unwrap();
    assert_eq!(parsed2.readings.len(), 2);
    assert_eq!(parsed2.readings[0].fields["col_0"], json!(10));
    assert_eq!(parsed2.readings[0].fields["col_1"], json!(20.5));
    assert_eq!(parsed2.readings[0].fields["col_2"], json!(true));
}

#[test]
fn sensor_parser_lines_hex_and_auto_fallback() {
    let prose = b"Booting firmware v1.2\r\nReady at https://qlinter.org\r\n";
    let parsed = parse_sensor_payload(prose, ParseMode::Auto).unwrap();
    assert_eq!(parsed.detected_mode, ParseMode::Lines);
    assert_eq!(parsed.readings.len(), 2);
    assert_eq!(parsed.readings[0].raw, "Booting firmware v1.2");

    // Non-UTF8 binary auto-detects as hex
    let bin = [0xAA, 0x55, 0x00, 0xFF];
    let hex_parsed = parse_sensor_payload(&bin, ParseMode::Auto).unwrap();
    assert_eq!(hex_parsed.detected_mode, ParseMode::Hex);
    assert_eq!(hex_parsed.readings[0].raw, "aa5500ff");
    assert_eq!(hex_parsed.readings[0].fields["bytes_len"], json!(4));

    // Explicit hex mode works on ASCII bytes too
    let explicit_hex = parse_sensor_payload(b"OK", ParseMode::Hex).unwrap();
    assert_eq!(explicit_hex.readings[0].raw, "4f4b");
}

// ============================================================================
// Registry & GATT Decoder Tests
// ============================================================================

#[test]
fn usb_registry_covers_boards_bridges_and_printers() {
    assert!(known_usb_devices().len() >= 30);

    let esp = lookup_usb_device(0x303A, 0x1001).unwrap();
    assert_eq!(esp.category, UsbDeviceCategory::Board);
    assert_eq!(esp.board_family, Some("esp32"));
    assert_eq!(esp.default_flash_tool, Some("esptool"));

    let pico = lookup_usb_device(0x2E8A, 0x0003).unwrap();
    assert_eq!(pico.default_flash_tool, Some("uf2"));

    let brother = lookup_usb_device(0x04F9, 0x209B).unwrap();
    assert_eq!(brother.category, UsbDeviceCategory::Printer);

    assert_eq!(lookup_usb_vendor(0x0A5F), Some("Zebra Technologies"));
    assert_eq!(lookup_usb_vendor(0x0922), Some("Dymo (Sanford)"));
    assert_eq!(lookup_usb_vendor(0x04B8), Some("Seiko Epson"));
    assert_eq!(lookup_usb_vendor(0x1A86), Some("WCH (QinHeng Electronics)"));
}

#[test]
fn gatt_uuid_resolution_and_decoders() {
    assert_eq!(
        bluetooth_base_uuid(0x2A19),
        "00002a19-0000-1000-8000-00805f9b34fb"
    );
    assert_eq!(
        resolve_gatt_uuid("battery").unwrap(),
        "00002a19-0000-1000-8000-00805f9b34fb"
    );
    assert_eq!(
        resolve_gatt_uuid("0x2A6E").unwrap(),
        "00002a6e-0000-1000-8000-00805f9b34fb"
    );
    assert_eq!(resolve_gatt_uuid("nus_tx").unwrap(), NORDIC_UART_TX_UUID);
    assert!(resolve_gatt_uuid("not-a-uuid").is_err());

    assert_eq!(lookup_gatt_service("180f").unwrap().name, "Battery Service");
    assert_eq!(
        lookup_gatt_characteristic("2a6f").unwrap().name,
        "Humidity"
    );

    // Battery Level (0x2A19)
    let bat = decode_gatt_value("2a19", &[87]);
    assert_eq!(bat.decoded, Some(json!(87)));
    assert_eq!(bat.unit.as_deref(), Some("%"));
    assert_eq!(bat.display.as_deref(), Some("87%"));

    // Temperature (0x2A6E): positive & negative
    let temp_pos = decode_gatt_value("0x2A6E", &2345i16.to_le_bytes());
    assert_eq!(temp_pos.decoded, Some(json!(23.45)));
    assert_eq!(temp_pos.display.as_deref(), Some("23.45 °C"));

    let temp_neg = decode_gatt_value("2a6e", &(-525i16).to_le_bytes());
    assert_eq!(temp_neg.decoded, Some(json!(-5.25)));
    assert_eq!(temp_neg.display.as_deref(), Some("-5.25 °C"));

    // Humidity (0x2A6F)
    let hum = decode_gatt_value("2a6f", &6120u16.to_le_bytes());
    assert_eq!(hum.decoded, Some(json!(61.2)));
    assert_eq!(hum.display.as_deref(), Some("61.20 %RH"));

    // Pressure (0x2A6D)
    let press = decode_gatt_value("2a6d", &1_013_250u32.to_le_bytes());
    assert_eq!(press.decoded, Some(json!(101325.0)));
    assert_eq!(press.unit.as_deref(), Some("Pa"));

    // Heart Rate (0x2A37): 8-bit bpm
    let hr8 = decode_gatt_value("2a37", &[0x00, 72]);
    assert_eq!(hr8.decoded.as_ref().unwrap()["bpm"], json!(72));
    assert_eq!(hr8.display.as_deref(), Some("72 bpm"));

    // Heart Rate (0x2A37): 16-bit bpm + contact + energy + RR interval (1024 = 1000ms)
    let hr16 = decode_gatt_value(
        "2a37",
        &[0x1F, 0xB4, 0x00, 0x2A, 0x00, 0x00, 0x04],
    );
    let obj = hr16.decoded.as_ref().unwrap();
    assert_eq!(obj["bpm"], json!(180));
    assert_eq!(obj["sensor_contact"], json!(true));
    assert_eq!(obj["energy_expended_kj"], json!(42));
    assert_eq!(obj["rr_intervals_ms"], json!([1000.0]));

    // UTF-8 Device Name & Nordic UART
    let name = decode_gatt_value("2a00", b"PicoSensor\0");
    assert_eq!(name.decoded, Some(json!("PicoSensor")));

    let nus = decode_gatt_value(NORDIC_UART_TX_UUID, b"temp=22.5");
    assert_eq!(nus.decoded, Some(json!("temp=22.5")));

    // Binary unknown characteristic falls back to hex display
    let unk = decode_gatt_value("12345678-1234-1234-1234-1234567890ab", &[0x00, 0xFF]);
    assert_eq!(unk.decoded, None);
    assert_eq!(unk.display.as_deref(), Some("0x00ff"));
}

// ============================================================================
// Config Persistence Tests
// ============================================================================

#[test]
fn config_load_save_and_alias_validation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");

    // Non-existent config loads cleanly as default
    let mut cfg = HwConfig::load_from(&path).unwrap();
    assert!(cfg.aliases.is_empty());

    cfg.set_alias("esp32", "serial:COM3").unwrap();
    cfg.set_alias("labeler", "printer:Brother QL-800").unwrap();
    cfg.defaults.baud = Some(115_200);
    cfg.save_to(&path).unwrap();

    let reloaded = HwConfig::load_from(&path).unwrap();
    assert_eq!(reloaded, cfg);
    assert_eq!(reloaded.get_alias("esp32"), Some("serial:COM3"));

    // Update & remove
    let mut updated = reloaded;
    assert!(updated.remove_alias("esp32"));
    assert!(!updated.remove_alias("esp32"));
    updated.save_to(&path).unwrap();

    let after_rm = HwConfig::load_from(&path).unwrap();
    assert_eq!(after_rm.get_alias("esp32"), None);
    assert_eq!(after_rm.get_alias("labeler"), Some("printer:Brother QL-800"));

    // Invalid alias names rejected
    assert!(after_rm.clone().set_alias("", "serial:COM3").is_err());
    assert!(after_rm.clone().set_alias("bad:name", "serial:COM3").is_err());
    assert!(after_rm.clone().set_alias("bad name", "serial:COM3").is_err());
    assert!(after_rm.clone().set_alias("ok_name", "").is_err());

    // Corrupt TOML rejected cleanly
    std::fs::write(&path, "not valid = [toml").unwrap();
    assert_eq!(HwConfig::load_from(&path).unwrap_err().code(), "INVALID_INPUT");
}

// ============================================================================
// Trait DTO & Enum Parsing Tests
// ============================================================================

#[test]
fn dto_conversions_and_enum_parsers() {
    let sp = SerialPortInfo {
        id: "serial:COM3".into(),
        port_name: "COM3".into(),
        port_kind: SerialPortKind::Usb,
        vid: Some(0x303A),
        pid: Some(0x1001),
        serial_number: Some("ABC".into()),
        manufacturer: Some("Espressif".into()),
        product: Some("ESP32-S3".into()),
        board_hint: Some("esp32".into()),
        default_flash_tool: Some("esptool".into()),
    };
    let s_sum = sp.to_device_summary();
    assert_eq!(s_sum.kind, DeviceKind::Serial);
    assert_eq!(s_sum.vid_pid().as_deref(), Some("303a:1001"));

    let usb = UsbDeviceInfo {
        id: "usb:2e8a:0003".into(),
        bus_id: "bus1".into(),
        device_address: 5,
        vid: 0x2E8A,
        pid: 0x0003,
        device_class: 0x00,
        device_subclass: 0x00,
        device_protocol: 0x00,
        class_name: "Defined at Interface".into(),
        manufacturer: None,
        product: None,
        serial_number: None,
        speed: Some("Full".into()),
        known_vendor: Some("Raspberry Pi".into()),
        known_product: Some("RP2040 Bootloader".into()),
        board_hint: Some("rp2040".into()),
        interfaces: vec![],
    };
    let u_sum = usb.to_device_summary();
    assert_eq!(u_sum.kind, DeviceKind::Usb);
    assert_eq!(u_sum.name, "RP2040 Bootloader");

    let ble = BleDeviceInfo {
        id: "ble:aa:bb:cc:dd:ee:ff".into(),
        address: "aa:bb:cc:dd:ee:ff".into(),
        name: Some("TempNode".into()),
        rssi: Some(-58),
        connectable: Some(true),
        services: vec!["0000181a-0000-1000-8000-00805f9b34fb".into()],
        manufacturer_data: BTreeMap::new(),
    };
    assert_eq!(ble.to_device_summary().kind, DeviceKind::Ble);

    let prn = PrinterInfo {
        id: "printer:Microsoft Print to PDF".into(),
        name: "Microsoft Print to PDF".into(),
        driver: Some("Microsoft Print To PDF".into()),
        port: Some("PORTPROMPT:".into()),
        status: "ready".into(),
        is_default: true,
        is_shared: false,
        location: None,
    };
    assert_eq!(prn.to_device_summary().kind, DeviceKind::Printer);

    assert_eq!(DeviceKind::from_str("bluetooth").unwrap(), DeviceKind::Ble);
    assert_eq!(ParseMode::from_str("ndjson").unwrap(), ParseMode::Json);
    assert_eq!(NewlineMode::from_str("crlf").unwrap().as_bytes(), b"\r\n");
    assert_eq!(
        SerialResetMode::from_str("1200-touch").unwrap(),
        SerialResetMode::Touch1200
    );
    assert_eq!(BoardFamily::from_str("pico").unwrap(), BoardFamily::Rp2040);
    assert_eq!(
        FlashToolKind::from_str("probe-rs").unwrap(),
        FlashToolKind::ProbeRs
    );
    assert_eq!(
        PrinterLanguage::from_str("esc-pos").unwrap(),
        PrinterLanguage::EscPos
    );
}
