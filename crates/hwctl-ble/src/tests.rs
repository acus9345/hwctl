//! Unit tests for `hwctl-ble` using a mock BLE transport plus a read-only
//! live adapter enumeration smoke test.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use btleplug::api::CharPropFlags;
use hwctl_core::device::{DeviceKind, DeviceSummary};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::registry::{
    bluetooth_base_uuid, NORDIC_UART_RX_UUID, NORDIC_UART_SERVICE_UUID, NORDIC_UART_TX_UUID,
};
use hwctl_core::safety::ApplyMode;
use hwctl_core::traits::{
    BleAdapterInfo, BleBackend, BleDeviceInfo, BleReadRequest, BleScanRequest,
    BleSubscribeRequest, BleWriteRequest,
};
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::{
    char_prop_flags_to_strings, BleNotificationStream, BlePeripheralHandle, BleRawCharacteristic,
    BleRawNotification, BleRawService, BleService, BleTransport, BtleplugBackend,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedWrite {
    device_id: String,
    service_uuid: Uuid,
    char_uuid: Uuid,
    payload: Vec<u8>,
    without_response: bool,
}

#[derive(Clone)]
struct MockPeripheralState {
    info: BleDeviceInfo,
    services: Vec<BleRawService>,
    values: Arc<Mutex<HashMap<Uuid, Vec<u8>>>>,
    writes: Arc<Mutex<Vec<RecordedWrite>>>,
    notifications: Arc<Mutex<Vec<(Duration, BleRawNotification)>>>,
    keep_stream_open: bool,
    connected: Arc<AtomicBool>,
    connect_calls: Arc<AtomicUsize>,
    disconnect_calls: Arc<AtomicUsize>,
    subscribe_calls: Arc<AtomicUsize>,
    unsubscribe_calls: Arc<AtomicUsize>,
}

impl MockPeripheralState {
    fn new(address: &str, name: Option<&str>, rssi: Option<i16>) -> Self {
        let addr_lower = address.to_ascii_lowercase();
        let info = BleDeviceInfo {
            id: DeviceSummary::canonical_id(DeviceKind::Ble, &addr_lower),
            address: addr_lower,
            name: name.map(ToString::to_string),
            rssi,
            connectable: Some(true),
            services: Vec::new(),
            manufacturer_data: BTreeMap::new(),
        };
        Self {
            info,
            services: Vec::new(),
            values: Arc::new(Mutex::new(HashMap::new())),
            writes: Arc::new(Mutex::new(Vec::new())),
            notifications: Arc::new(Mutex::new(Vec::new())),
            keep_stream_open: false,
            connected: Arc::new(AtomicBool::new(false)),
            connect_calls: Arc::new(AtomicUsize::new(0)),
            disconnect_calls: Arc::new(AtomicUsize::new(0)),
            subscribe_calls: Arc::new(AtomicUsize::new(0)),
            unsubscribe_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn with_advertised_services(mut self, uuids: &[&str]) -> Self {
        self.info.services = uuids.iter().map(|s| s.to_ascii_lowercase()).collect();
        self
    }

    fn with_gatt_service(mut self, service: BleRawService) -> Self {
        self.services.push(service);
        self
    }

    fn with_char_value(self, uuid: Uuid, value: Vec<u8>) -> Self {
        self.values.lock().unwrap().insert(uuid, value);
        self
    }

    fn with_notifications(
        mut self,
        events: Vec<(Duration, BleRawNotification)>,
        keep_open: bool,
    ) -> Self {
        *self.notifications.lock().unwrap() = events;
        self.keep_stream_open = keep_open;
        self
    }
}

#[derive(Clone)]
struct MockPeripheral {
    state: MockPeripheralState,
}

#[async_trait]
impl BlePeripheralHandle for MockPeripheral {
    async fn device_info(&self) -> HwResult<BleDeviceInfo> {
        Ok(self.state.info.clone())
    }

    async fn is_connected(&self) -> HwResult<bool> {
        Ok(self.state.connected.load(Ordering::SeqCst))
    }

    async fn connect(&self, _timeout: Duration) -> HwResult<()> {
        self.state.connect_calls.fetch_add(1, Ordering::SeqCst);
        self.state.connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn disconnect(&self) -> HwResult<()> {
        self.state.disconnect_calls.fetch_add(1, Ordering::SeqCst);
        self.state.connected.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn discover_services(&self, _timeout: Duration) -> HwResult<()> {
        Ok(())
    }

    fn services(&self) -> Vec<BleRawService> {
        self.state.services.clone()
    }

    async fn read(
        &self,
        _service_uuid: Uuid,
        char_uuid: Uuid,
        _timeout: Duration,
    ) -> HwResult<Vec<u8>> {
        self.state
            .values
            .lock()
            .unwrap()
            .get(&char_uuid)
            .cloned()
            .ok_or_else(|| HwError::not_found(format!("no mock value for {char_uuid}")))
    }

    async fn write(
        &self,
        service_uuid: Uuid,
        char_uuid: Uuid,
        payload: &[u8],
        without_response: bool,
        _timeout: Duration,
    ) -> HwResult<()> {
        self.state.writes.lock().unwrap().push(RecordedWrite {
            device_id: self.state.info.id.clone(),
            service_uuid,
            char_uuid,
            payload: payload.to_vec(),
            without_response,
        });
        Ok(())
    }

    async fn notifications(&self) -> HwResult<BleNotificationStream> {
        let events = self.state.notifications.lock().unwrap().clone();
        let keep_open = self.state.keep_stream_open;
        let (tx, rx) = mpsc::unbounded_channel();

        tokio::spawn(async move {
            for (delay, notif) in events {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                if tx.send(notif).is_err() {
                    return;
                }
            }
            if keep_open {
                // Keep channel open until receiver is dropped (tests bounded timeout).
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let stream = futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }

    async fn subscribe(
        &self,
        _service_uuid: Uuid,
        _char_uuid: Uuid,
        _timeout: Duration,
    ) -> HwResult<()> {
        self.state.subscribe_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn unsubscribe(&self, _service_uuid: Uuid, _char_uuid: Uuid) -> HwResult<()> {
        self.state.unsubscribe_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct MockBleTransport {
    adapters: Vec<BleAdapterInfo>,
    peripherals: Vec<MockPeripheralState>,
    scan_calls: Arc<AtomicUsize>,
    last_scan_service_filter: Arc<Mutex<Option<Uuid>>>,
}

impl MockBleTransport {
    fn new(adapters: Vec<BleAdapterInfo>, peripherals: Vec<MockPeripheralState>) -> Self {
        Self {
            adapters,
            peripherals,
            scan_calls: Arc::new(AtomicUsize::new(0)),
            last_scan_service_filter: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait]
impl BleTransport for MockBleTransport {
    type Peripheral = MockPeripheral;

    async fn list_adapters(&self) -> HwResult<Vec<BleAdapterInfo>> {
        Ok(self.adapters.clone())
    }

    async fn scan(
        &self,
        _duration: Duration,
        service_uuid: Option<Uuid>,
    ) -> HwResult<Vec<BleDeviceInfo>> {
        self.scan_calls.fetch_add(1, Ordering::SeqCst);
        *self.last_scan_service_filter.lock().unwrap() = service_uuid;
        // Deliberately return ALL peripherals (ignoring OS filter) to verify software filtering.
        Ok(self.peripherals.iter().map(|p| p.info.clone()).collect())
    }

    async fn known_peripherals(&self) -> HwResult<Vec<Self::Peripheral>> {
        Ok(Vec::new())
    }

    async fn discover_peripherals(
        &self,
        _duration: Duration,
        _early_match_address: Option<&str>,
    ) -> HwResult<Vec<Self::Peripheral>> {
        self.scan_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .peripherals
            .iter()
            .cloned()
            .map(|state| MockPeripheral { state })
            .collect())
    }
}

fn uuid_16(short: u16) -> Uuid {
    Uuid::parse_str(&bluetooth_base_uuid(short)).unwrap()
}

fn make_sensor_peripheral() -> MockPeripheralState {
    let battery_svc = uuid_16(0x180F);
    let battery_char = uuid_16(0x2A19);
    let env_svc = uuid_16(0x181A);
    let temp_char = uuid_16(0x2A6E);
    let hum_char = uuid_16(0x2A6F);
    let hr_svc = uuid_16(0x180D);
    let hr_char = uuid_16(0x2A37);
    let gap_svc = uuid_16(0x1800);
    let name_char = uuid_16(0x2A00);
    let nus_svc = Uuid::parse_str(NORDIC_UART_SERVICE_UUID).unwrap();
    let nus_rx = Uuid::parse_str(NORDIC_UART_RX_UUID).unwrap();
    let nus_tx = Uuid::parse_str(NORDIC_UART_TX_UUID).unwrap();
    let custom_svc = Uuid::parse_str("12345678-1234-5678-1234-56789abcdef0").unwrap();
    let custom_char = Uuid::parse_str("12345678-1234-5678-1234-56789abcdef1").unwrap();

    MockPeripheralState::new("AA:BB:CC:DD:EE:01", Some("EnvSensor-Lab"), Some(-54))
        .with_advertised_services(&[
            &bluetooth_base_uuid(0x180F),
            &bluetooth_base_uuid(0x181A),
            NORDIC_UART_SERVICE_UUID,
        ])
        .with_gatt_service(BleRawService {
            uuid: battery_svc,
            primary: true,
            characteristics: vec![BleRawCharacteristic {
                uuid: battery_char,
                service_uuid: battery_svc,
                properties: vec!["read".into(), "notify".into()],
            }],
        })
        .with_gatt_service(BleRawService {
            uuid: env_svc,
            primary: true,
            characteristics: vec![
                BleRawCharacteristic {
                    uuid: temp_char,
                    service_uuid: env_svc,
                    properties: vec!["read".into(), "notify".into()],
                },
                BleRawCharacteristic {
                    uuid: hum_char,
                    service_uuid: env_svc,
                    properties: vec!["read".into()],
                },
            ],
        })
        .with_gatt_service(BleRawService {
            uuid: hr_svc,
            primary: true,
            characteristics: vec![BleRawCharacteristic {
                uuid: hr_char,
                service_uuid: hr_svc,
                properties: vec!["read".into(), "notify".into()],
            }],
        })
        .with_gatt_service(BleRawService {
            uuid: gap_svc,
            primary: true,
            characteristics: vec![BleRawCharacteristic {
                uuid: name_char,
                service_uuid: gap_svc,
                properties: vec!["read".into()],
            }],
        })
        .with_gatt_service(BleRawService {
            uuid: nus_svc,
            primary: true,
            characteristics: vec![
                BleRawCharacteristic {
                    uuid: nus_rx,
                    service_uuid: nus_svc,
                    properties: vec!["write".into(), "write_without_response".into()],
                },
                BleRawCharacteristic {
                    uuid: nus_tx,
                    service_uuid: nus_svc,
                    properties: vec!["notify".into()],
                },
            ],
        })
        .with_gatt_service(BleRawService {
            uuid: custom_svc,
            primary: false,
            characteristics: vec![BleRawCharacteristic {
                uuid: custom_char,
                service_uuid: custom_svc,
                properties: vec!["read".into(), "write".into()],
            }],
        })
        .with_char_value(battery_char, vec![87]) // 87%
        .with_char_value(temp_char, 2345_i16.to_le_bytes().to_vec()) // 23.45 °C
        .with_char_value(hum_char, 6125_u16.to_le_bytes().to_vec()) // 61.25 %RH
        .with_char_value(hr_char, vec![0x06, 72]) // 72 bpm, contact detected
        .with_char_value(name_char, b"EnvSensor-Lab".to_vec())
        .with_char_value(custom_char, vec![0xDE, 0xAD, 0xBE, 0xEF])
}

#[test]
fn char_prop_flags_conversion_preserves_stable_order() {
    let flags = CharPropFlags::READ | CharPropFlags::WRITE_WITHOUT_RESPONSE | CharPropFlags::NOTIFY;
    assert_eq!(
        char_prop_flags_to_strings(flags),
        vec!["read", "write_without_response", "notify"]
    );
    assert!(char_prop_flags_to_strings(CharPropFlags::empty()).is_empty());
}

#[tokio::test]
async fn list_adapters_returns_transport_adapters() {
    let transport = MockBleTransport::new(
        vec![BleAdapterInfo {
            id: "ble-adapter:11:22:33:44:55:66".to_string(),
            name: "WinRT".to_string(),
            powered: Some(true),
        }],
        vec![],
    );
    let svc = BleService::new(transport);
    let adapters = svc.list_adapters().await.unwrap();
    assert_eq!(adapters.len(), 1);
    assert_eq!(adapters[0].id, "ble-adapter:11:22:33:44:55:66");
    assert_eq!(adapters[0].powered, Some(true));
}

#[tokio::test]
async fn scan_filters_by_name_and_service_and_sorts_by_rssi() {
    let p_weak = MockPeripheralState::new("aa:bb:cc:dd:ee:02", Some("EnvSensor-Remote"), Some(-82))
        .with_advertised_services(&[&bluetooth_base_uuid(0x181A)]);
    let p_strong = make_sensor_peripheral(); // RSSI -54, has 0x180F, 0x181A, NUS
    let p_unnamed = MockPeripheralState::new("aa:bb:cc:dd:ee:03", None, Some(-40))
        .with_advertised_services(&[&bluetooth_base_uuid(0x181A)]);
    let p_other = MockPeripheralState::new("aa:bb:cc:dd:ee:04", Some("SmartBulb"), Some(-45))
        .with_advertised_services(&[&bluetooth_base_uuid(0x180F)]);

    let transport = MockBleTransport::new(vec![], vec![p_weak, p_unnamed, p_other, p_strong]);
    let svc = BleService::new(transport);

    // Unfiltered scan: strongest RSSI first (-40, -45, -54, -82).
    let all = svc
        .scan(&BleScanRequest {
            timeout_ms: 500,
            name_filter: None,
            service_filter: None,
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all[0].rssi, Some(-40));
    assert_eq!(all[1].rssi, Some(-45));
    assert_eq!(all[2].rssi, Some(-54));
    assert_eq!(all[3].rssi, Some(-82));

    // Name filter (case-insensitive substring) excludes unnamed and non-matching devices.
    let by_name = svc
        .scan(&BleScanRequest {
            timeout_ms: 500,
            name_filter: Some("envsensor".into()),
            service_filter: None,
        })
        .await
        .unwrap();
    assert_eq!(by_name.len(), 2);
    assert_eq!(by_name[0].name.as_deref(), Some("EnvSensor-Lab"));
    assert_eq!(by_name[1].name.as_deref(), Some("EnvSensor-Remote"));

    // Service filter accepts friendly registry alias ("battery_service") and 16-bit hex ("181a").
    let by_svc = svc
        .scan(&BleScanRequest {
            timeout_ms: 500,
            name_filter: None,
            service_filter: Some("battery_service".into()),
        })
        .await
        .unwrap();
    assert_eq!(by_svc.len(), 2);
    assert_eq!(by_svc[0].name.as_deref(), Some("SmartBulb"));
    assert_eq!(by_svc[1].name.as_deref(), Some("EnvSensor-Lab"));
    assert_eq!(
        *svc.transport().last_scan_service_filter.lock().unwrap(),
        Some(uuid_16(0x180F))
    );

    // Combined name + 16-bit service filter.
    let combined = svc
        .scan(&BleScanRequest {
            timeout_ms: 500,
            name_filter: Some("lab".into()),
            service_filter: Some("0x181A".into()),
        })
        .await
        .unwrap();
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].id, "ble:aa:bb:cc:dd:ee:01");

    // Invalid service filter and invalid timeout return InvalidInput.
    let err_svc = svc
        .scan(&BleScanRequest {
            timeout_ms: 500,
            name_filter: None,
            service_filter: Some("not-a-uuid".into()),
        })
        .await
        .unwrap_err();
    assert!(matches!(err_svc, HwError::InvalidInput { .. }));

    let err_timeout = svc
        .scan(&BleScanRequest {
            timeout_ms: 0,
            name_filter: None,
            service_filter: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err_timeout, HwError::InvalidInput { .. }));
}

#[tokio::test]
async fn selector_matching_handles_id_mac_substring_alias_ambiguity_and_wrong_kind() {
    let p1 = make_sensor_peripheral(); // ble:aa:bb:cc:dd:ee:01 / EnvSensor-Lab
    let p2 = MockPeripheralState::new("aa:bb:cc:dd:ee:02", Some("EnvSensor-Garage"), Some(-68));

    let mut aliases = BTreeMap::new();
    aliases.insert("lab".to_string(), "ble:aa:bb:cc:dd:ee:01".to_string());

    let svc = BleService::with_aliases(MockBleTransport::new(vec![], vec![p1, p2]), aliases);

    // Exact canonical ID
    let d = svc.device_info("ble:aa:bb:cc:dd:ee:01", 2000).await.unwrap();
    assert_eq!(d.device.id, "ble:aa:bb:cc:dd:ee:01");

    // Raw MAC address (uppercase and hyphen-separated)
    let d = svc.device_info("AA:BB:CC:DD:EE:01", 2000).await.unwrap();
    assert_eq!(d.device.id, "ble:aa:bb:cc:dd:ee:01");
    let d = svc.device_info("AA-BB-CC-DD-EE-01", 2000).await.unwrap();
    assert_eq!(d.device.id, "ble:aa:bb:cc:dd:ee:01");

    // Unique substring
    let d = svc.device_info("garage", 2000).await.unwrap();
    assert_eq!(d.device.id, "ble:aa:bb:cc:dd:ee:02");

    // User alias
    let d = svc.device_info("lab", 2000).await.unwrap();
    assert_eq!(d.device.id, "ble:aa:bb:cc:dd:ee:01");

    // Ambiguous substring returns AmbiguousDevice with both candidates
    let err = svc.device_info("EnvSensor", 2000).await.unwrap_err();
    match err {
        HwError::AmbiguousDevice { candidates, .. } => {
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected AmbiguousDevice, got {other:?}"),
    }

    // Wrong kind prefix rejected immediately
    let err = svc.device_info("usb:303a:1001", 2000).await.unwrap_err();
    assert!(matches!(err, HwError::InvalidInput { .. }));

    // Non-existent device returns NotFound
    let err = svc.device_info("ble:ff:ff:ff:ff:ff:ff", 2000).await.unwrap_err();
    assert!(matches!(err, HwError::NotFound { .. }));
}

#[tokio::test]
async fn device_info_enriches_standard_gatt_names_and_disconnects() {
    let p = make_sensor_peripheral();
    let connect_calls = p.connect_calls.clone();
    let disconnect_calls = p.disconnect_calls.clone();

    let svc = BleService::new(MockBleTransport::new(vec![], vec![p]));
    let detail = svc.device_info("EnvSensor-Lab", 2000).await.unwrap();

    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(disconnect_calls.load(Ordering::SeqCst), 1);

    let battery_svc = detail
        .services
        .iter()
        .find(|s| s.uuid == bluetooth_base_uuid(0x180F))
        .expect("battery service present");
    assert_eq!(battery_svc.name.as_deref(), Some("Battery Service"));
    assert_eq!(battery_svc.characteristics.len(), 1);
    assert_eq!(
        battery_svc.characteristics[0].name.as_deref(),
        Some("Battery Level")
    );
    assert_eq!(
        battery_svc.characteristics[0].properties,
        vec!["read", "notify"]
    );

    let nus_svc = detail
        .services
        .iter()
        .find(|s| s.uuid == NORDIC_UART_SERVICE_UUID)
        .expect("NUS service present");
    assert_eq!(nus_svc.name.as_deref(), Some("Nordic UART Service"));
    assert_eq!(nus_svc.characteristics.len(), 2);
    assert_eq!(
        nus_svc.characteristics[0].name.as_deref(),
        Some("Nordic UART RX")
    );
    assert_eq!(
        nus_svc.characteristics[1].name.as_deref(),
        Some("Nordic UART TX")
    );

    let custom_svc = detail
        .services
        .iter()
        .find(|s| s.uuid == "12345678-1234-5678-1234-56789abcdef0")
        .expect("custom service present");
    assert_eq!(custom_svc.name, None);
    assert!(!custom_svc.primary);
    assert_eq!(custom_svc.characteristics[0].name, None);
}

#[tokio::test]
async fn read_characteristic_decodes_standard_gatt_sensors_and_utf8() {
    let svc = BleService::new(MockBleTransport::new(vec![], vec![make_sensor_peripheral()]));

    // Battery Level via friendly alias
    let batt = svc
        .read_characteristic(&BleReadRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "battery".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap();
    assert_eq!(batt.characteristic, bluetooth_base_uuid(0x2A19));
    assert_eq!(batt.value.name.as_deref(), Some("Battery Level"));
    assert_eq!(batt.value.decoded, Some(json!(87)));
    assert_eq!(batt.value.unit.as_deref(), Some("%"));
    assert_eq!(batt.value.display.as_deref(), Some("87%"));

    // Temperature via 16-bit 0x2A6E
    let temp = svc
        .read_characteristic(&BleReadRequest {
            target: "ble:aa:bb:cc:dd:ee:01".into(),
            characteristic: "0x2A6E".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap();
    assert_eq!(temp.value.decoded, Some(json!(23.45)));
    assert_eq!(temp.value.unit.as_deref(), Some("°C"));

    // Humidity via short hex 2a6f
    let hum = svc
        .read_characteristic(&BleReadRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "2a6f".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap();
    assert_eq!(hum.value.decoded, Some(json!(61.25)));
    assert_eq!(hum.value.unit.as_deref(), Some("%RH"));

    // Heart Rate via alias
    let hr = svc
        .read_characteristic(&BleReadRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "heart_rate".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap();
    assert_eq!(
        hr.value.decoded,
        Some(json!({ "bpm": 72, "sensor_contact": true }))
    );

    // UTF-8 Device Name
    let name = svc
        .read_characteristic(&BleReadRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "device_name".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap();
    assert_eq!(name.value.decoded, Some(json!("EnvSensor-Lab")));

    // Unknown binary characteristic falls back to raw_hex
    let custom = svc
        .read_characteristic(&BleReadRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "12345678-1234-5678-1234-56789abcdef1".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap();
    assert_eq!(custom.value.raw_hex, "deadbeef");
    assert_eq!(custom.value.decoded, None);
}

#[tokio::test]
async fn read_characteristic_rejects_unreadable_and_missing_characteristics() {
    let svc = BleService::new(MockBleTransport::new(vec![], vec![make_sensor_peripheral()]));

    // NUS RX only supports write / write_without_response (not read).
    let err = svc
        .read_characteristic(&BleReadRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "nus_rx".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, HwError::Unsupported { .. }));

    // Characteristic not present on peripheral.
    let err = svc
        .read_characteristic(&BleReadRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "pressure".into(),
            timeout_ms: 2000,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, HwError::NotFound { .. }));
}

#[tokio::test]
async fn subscribe_stops_at_max_count_and_filters_unrelated_characteristics() {
    let env_svc = uuid_16(0x181A);
    let temp_char = uuid_16(0x2A6E);
    let batt_svc = uuid_16(0x180F);
    let batt_char = uuid_16(0x2A19);

    let p = make_sensor_peripheral().with_notifications(
        vec![
            (
                Duration::from_millis(5),
                BleRawNotification {
                    service_uuid: batt_svc,
                    char_uuid: batt_char, // Unrelated char — must be ignored!
                    value: vec![50],
                },
            ),
            (
                Duration::from_millis(5),
                BleRawNotification {
                    service_uuid: env_svc,
                    char_uuid: temp_char,
                    value: 2100_i16.to_le_bytes().to_vec(), // 21.00 °C
                },
            ),
            (
                Duration::from_millis(5),
                BleRawNotification {
                    service_uuid: env_svc,
                    char_uuid: temp_char,
                    value: 2150_i16.to_le_bytes().to_vec(), // 21.50 °C
                },
            ),
            (
                Duration::from_millis(5),
                BleRawNotification {
                    service_uuid: env_svc,
                    char_uuid: temp_char,
                    value: 2200_i16.to_le_bytes().to_vec(), // Should not be collected (max_count = 2)
                },
            ),
        ],
        true,
    );
    let sub_calls = p.subscribe_calls.clone();
    let unsub_calls = p.unsubscribe_calls.clone();
    let disconn_calls = p.disconnect_calls.clone();

    let svc = BleService::new(MockBleTransport::new(vec![], vec![p]));
    let res = svc
        .subscribe(&BleSubscribeRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "temperature".into(),
            max_count: 2,
            timeout_ms: 2000,
        })
        .await
        .unwrap();

    assert_eq!(res.stopped_reason, "count_reached");
    assert_eq!(res.notifications.len(), 2);
    assert_eq!(res.notifications[0].index, 0);
    assert_eq!(res.notifications[0].value.decoded, Some(json!(21.0)));
    assert_eq!(res.notifications[1].index, 1);
    assert_eq!(res.notifications[1].value.decoded, Some(json!(21.5)));
    assert_eq!(sub_calls.load(Ordering::SeqCst), 1);
    assert_eq!(unsub_calls.load(Ordering::SeqCst), 1);
    assert_eq!(disconn_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn subscribe_stops_on_timeout_and_stream_end_and_rejects_non_notifiable() {
    let env_svc = uuid_16(0x181A);
    let temp_char = uuid_16(0x2A6E);

    // Timeout case: emits 1 event then keeps stream open past 120ms deadline.
    let p_timeout = make_sensor_peripheral().with_notifications(
        vec![(
            Duration::from_millis(10),
            BleRawNotification {
                service_uuid: env_svc,
                char_uuid: temp_char,
                value: 2500_i16.to_le_bytes().to_vec(),
            },
        )],
        true,
    );
    let svc_timeout = BleService::new(MockBleTransport::new(vec![], vec![p_timeout]));
    let res = svc_timeout
        .subscribe(&BleSubscribeRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "temp".into(),
            max_count: 10,
            timeout_ms: 120,
        })
        .await
        .unwrap();
    assert_eq!(res.stopped_reason, "timeout");
    assert_eq!(res.notifications.len(), 1);
    assert_eq!(res.notifications[0].value.decoded, Some(json!(25.0)));

    // Stream-end case: finite stream closes cleanly after 1 event.
    let p_end = make_sensor_peripheral().with_notifications(
        vec![(
            Duration::from_millis(5),
            BleRawNotification {
                service_uuid: env_svc,
                char_uuid: temp_char,
                value: 1900_i16.to_le_bytes().to_vec(),
            },
        )],
        false,
    );
    let svc_end = BleService::new(MockBleTransport::new(vec![], vec![p_end]));
    let res_end = svc_end
        .subscribe(&BleSubscribeRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "temp".into(),
            max_count: 5,
            timeout_ms: 2000,
        })
        .await
        .unwrap();
    assert_eq!(res_end.stopped_reason, "stream_ended");
    assert_eq!(res_end.notifications.len(), 1);

    // Time-bounded mode (max_count == 0) collects until timeout.
    let p_zero_count = make_sensor_peripheral().with_notifications(
        vec![(
            Duration::from_millis(10),
            BleRawNotification {
                service_uuid: env_svc,
                char_uuid: temp_char,
                value: 2600_i16.to_le_bytes().to_vec(),
            },
        )],
        true,
    );
    let svc_zero = BleService::new(MockBleTransport::new(vec![], vec![p_zero_count]));
    let res_zero = svc_zero
        .subscribe(&BleSubscribeRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "temp".into(),
            max_count: 0,
            timeout_ms: 100,
        })
        .await
        .unwrap();
    assert_eq!(res_zero.stopped_reason, "timeout");
    assert_eq!(res_zero.notifications.len(), 1);
    assert_eq!(res_zero.notifications[0].value.decoded, Some(json!(26.0)));

    // Non-notifiable characteristic (humidity only has "read") is rejected.
    let err = svc_end
        .subscribe(&BleSubscribeRequest {
            target: "EnvSensor-Lab".into(),
            characteristic: "humidity".into(),
            max_count: 1,
            timeout_ms: 1000,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, HwError::Unsupported { .. }));
}

#[tokio::test]
async fn write_characteristic_dry_run_previews_without_touching_hardware() {
    let p = make_sensor_peripheral();
    let writes = p.writes.clone();
    let connect_calls = p.connect_calls.clone();
    let transport = MockBleTransport::new(vec![], vec![p]);
    let scan_calls = transport.scan_calls.clone();

    let svc = BleService::new(transport);

    let res = svc
        .write_characteristic(
            &BleWriteRequest {
                target: "AA:BB:CC:DD:EE:01".into(),
                characteristic: "nus_rx".into(),
                payload: b"LED=ON\n".to_vec(),
                without_response: true,
                timeout_ms: 5000,
            },
            ApplyMode::DryRun,
        )
        .await
        .unwrap();

    assert!(res.dry_run);
    assert_eq!(res.target, "ble:aa:bb:cc:dd:ee:01");
    assert_eq!(res.characteristic, NORDIC_UART_RX_UUID);
    assert_eq!(res.bytes_written, 0);
    assert!(res.without_response);

    let preview = res.preview.expect("dry-run must return ActionPreview");
    assert_eq!(preview.action, "ble.write");
    assert_eq!(preview.bytes_len, Some(7));
    assert_eq!(preview.payload_preview.as_deref(), Some("\"LED=ON\\n\""));
    assert!(preview
        .safety_checks
        .iter()
        .any(|c| c.name == "apply_gate" && !c.passed));
    assert_eq!(preview.details["without_response"], json!(true));
    assert_eq!(preview.details["characteristic_name"], json!("Nordic UART RX"));

    // Guarantee ZERO hardware interaction in dry-run mode.
    assert!(writes.lock().unwrap().is_empty());
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
    assert_eq!(scan_calls.load(Ordering::SeqCst), 0);

    // Dry-run still validates inputs.
    let bad_kind = svc
        .write_characteristic(
            &BleWriteRequest {
                target: "serial:COM3".into(),
                characteristic: "nus_rx".into(),
                payload: vec![1],
                without_response: false,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun,
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_kind, HwError::InvalidInput { .. }));

    let bad_char = svc
        .write_characteristic(
            &BleWriteRequest {
                target: "ble:aa:bb:cc:dd:ee:01".into(),
                characteristic: "unknown_char".into(),
                payload: vec![1],
                without_response: false,
                timeout_ms: 1000,
            },
            ApplyMode::DryRun,
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_char, HwError::InvalidInput { .. }));
}

#[tokio::test]
async fn write_characteristic_apply_executes_with_and_without_response() {
    let p = make_sensor_peripheral();
    let writes = p.writes.clone();
    let disconnect_calls = p.disconnect_calls.clone();

    let svc = BleService::new(MockBleTransport::new(vec![], vec![p]));

    // Write with response
    let res1 = svc
        .write_characteristic(
            &BleWriteRequest {
                target: "EnvSensor-Lab".into(),
                characteristic: "nus_rx".into(),
                payload: vec![0x01, 0x02, 0x03],
                without_response: false,
                timeout_ms: 2000,
            },
            ApplyMode::Apply,
        )
        .await
        .unwrap();
    assert!(!res1.dry_run);
    assert_eq!(res1.target, "ble:aa:bb:cc:dd:ee:01");
    assert_eq!(res1.bytes_written, 3);
    assert!(!res1.without_response);
    assert!(res1.preview.is_none());

    // Write without response
    let res2 = svc
        .write_characteristic(
            &BleWriteRequest {
                target: "EnvSensor-Lab".into(),
                characteristic: "nus_rx".into(),
                payload: b"PING".to_vec(),
                without_response: true,
                timeout_ms: 2000,
            },
            ApplyMode::Apply,
        )
        .await
        .unwrap();
    assert!(!res2.dry_run);
    assert_eq!(res2.bytes_written, 4);
    assert!(res2.without_response);

    {
        let recorded = writes.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].payload, vec![0x01, 0x02, 0x03]);
        assert!(!recorded[0].without_response);
        assert_eq!(recorded[1].payload, b"PING");
        assert!(recorded[1].without_response);
    }
    assert_eq!(disconnect_calls.load(Ordering::SeqCst), 2);

    // Custom char only supports `write`, so `without_response: true` is rejected!
    let err = svc
        .write_characteristic(
            &BleWriteRequest {
                target: "EnvSensor-Lab".into(),
                characteristic: "12345678-1234-5678-1234-56789abcdef1".into(),
                payload: vec![0xAA],
                without_response: true,
                timeout_ms: 2000,
            },
            ApplyMode::Apply,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, HwError::Unsupported { .. }));
}

#[tokio::test]
async fn live_list_adapters_read_only_smoke() {
    // Strictly read-only enumeration of local OS Bluetooth adapters (never scans, connects, or writes).
    let backend = BtleplugBackend::new();
    match backend.list_adapters().await {
        Ok(adapters) => {
            for adapter in adapters {
                assert!(!adapter.id.is_empty());
                assert!(!adapter.name.is_empty());
            }
        }
        Err(HwError::Backend { subsystem, .. }) if subsystem == "ble" => {
            // Headless CI runners (e.g. ubuntu-latest without org.bluez / D-Bus daemon)
            // legitimately fail adapter enumeration with a BLE backend error.
        }
        Err(HwError::Unsupported { .. }) => {}
        Err(other) => panic!("unexpected error from live list_adapters smoke test: {other:?}"),
    }
}
