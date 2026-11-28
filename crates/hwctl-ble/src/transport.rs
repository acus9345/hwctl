//! BLE transport abstraction and `btleplug` platform implementation.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use btleplug::api::{
    BDAddr, Central, CentralEvent, CentralState, CharPropFlags, Manager as _, Peripheral as _,
    ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::stream::{Stream, StreamExt};
use hwctl_core::device::{DeviceKind, DeviceSummary};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::traits::{BleAdapterInfo, BleDeviceInfo};
use tokio::sync::OnceCell;
use uuid::Uuid;

/// Boxed async stream of raw BLE characteristic notifications.
pub type BleNotificationStream = Pin<Box<dyn Stream<Item = BleRawNotification> + Send>>;

/// Raw GATT notification event delivered by a BLE transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleRawNotification {
    pub service_uuid: Uuid,
    pub char_uuid: Uuid,
    pub value: Vec<u8>,
}

/// Raw GATT characteristic metadata returned by a BLE transport before registry enrichment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleRawCharacteristic {
    pub uuid: Uuid,
    pub service_uuid: Uuid,
    pub properties: Vec<String>,
}

/// Raw GATT service metadata returned by a BLE transport before registry enrichment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleRawService {
    pub uuid: Uuid,
    pub primary: bool,
    pub characteristics: Vec<BleRawCharacteristic>,
}

/// Convert `btleplug` characteristic property flags into stable lowercase strings.
pub fn char_prop_flags_to_strings(flags: CharPropFlags) -> Vec<String> {
    let mut out = Vec::new();
    let table: &[(CharPropFlags, &str)] = &[
        (CharPropFlags::BROADCAST, "broadcast"),
        (CharPropFlags::READ, "read"),
        (CharPropFlags::WRITE_WITHOUT_RESPONSE, "write_without_response"),
        (CharPropFlags::WRITE, "write"),
        (CharPropFlags::NOTIFY, "notify"),
        (CharPropFlags::INDICATE, "indicate"),
        (
            CharPropFlags::AUTHENTICATED_SIGNED_WRITES,
            "authenticated_signed_writes",
        ),
        (CharPropFlags::EXTENDED_PROPERTIES, "extended_properties"),
    ];
    for &(flag, label) in table {
        if flags.contains(flag) {
            out.push(label.to_string());
        }
    }
    out
}

/// Handle to a single discovered BLE peripheral.
#[async_trait]
pub trait BlePeripheralHandle: Send + Sync {
    async fn device_info(&self) -> HwResult<BleDeviceInfo>;
    async fn is_connected(&self) -> HwResult<bool>;
    async fn connect(&self, timeout: Duration) -> HwResult<()>;
    async fn disconnect(&self) -> HwResult<()>;
    async fn discover_services(&self, timeout: Duration) -> HwResult<()>;
    fn services(&self) -> Vec<BleRawService>;
    async fn read(&self, service_uuid: Uuid, char_uuid: Uuid, timeout: Duration)
        -> HwResult<Vec<u8>>;
    async fn write(
        &self,
        service_uuid: Uuid,
        char_uuid: Uuid,
        payload: &[u8],
        without_response: bool,
        timeout: Duration,
    ) -> HwResult<()>;
    async fn notifications(&self) -> HwResult<BleNotificationStream>;
    async fn subscribe(&self, service_uuid: Uuid, char_uuid: Uuid, timeout: Duration)
        -> HwResult<()>;
    async fn unsubscribe(&self, service_uuid: Uuid, char_uuid: Uuid) -> HwResult<()>;
}

/// Low-level BLE adapter transport implemented by `BtleplugTransport` and test mocks.
#[async_trait]
pub trait BleTransport: Send + Sync {
    type Peripheral: BlePeripheralHandle;

    async fn list_adapters(&self) -> HwResult<Vec<BleAdapterInfo>>;

    /// Scan for nearby BLE peripherals for `duration`, optionally hinting `service_uuid` to the OS.
    async fn scan(
        &self,
        duration: Duration,
        service_uuid: Option<Uuid>,
    ) -> HwResult<Vec<BleDeviceInfo>>;

    /// Return peripherals already known/cached by the adapter without starting a new scan.
    async fn known_peripherals(&self) -> HwResult<Vec<Self::Peripheral>>;

    /// Run a bounded discovery scan up to `duration`, stopping early if `early_match_address`
    /// (lowercase address string) is observed, and return all discovered peripherals.
    async fn discover_peripherals(
        &self,
        duration: Duration,
        early_match_address: Option<&str>,
    ) -> HwResult<Vec<Self::Peripheral>>;
}

/// Production BLE transport backed by `btleplug` (WinRT on Windows, CoreBluetooth on macOS, BlueZ on Linux).
pub struct BtleplugTransport {
    manager: OnceCell<Manager>,
}

impl BtleplugTransport {
    pub fn new() -> Self {
        Self {
            manager: OnceCell::new(),
        }
    }

    async fn manager(&self) -> HwResult<&Manager> {
        self.manager
            .get_or_try_init(|| async {
                Manager::new()
                    .await
                    .map_err(|e| map_btleplug_error("ble.init", e))
            })
            .await
    }

    async fn select_adapter(&self) -> HwResult<Adapter> {
        let manager = self.manager().await?;
        let adapters = manager
            .adapters()
            .await
            .map_err(|e| map_btleplug_error("ble.adapters", e))?;

        if adapters.is_empty() {
            return Err(HwError::not_found_with_hint(
                "no Bluetooth LE adapter found",
                "Ensure a Bluetooth radio is attached and enabled in system settings.",
            ));
        }

        let mut fallback: Option<(Adapter, Option<CentralState>)> = None;
        for adapter in adapters {
            let state = adapter.adapter_state().await.ok();
            if state == Some(CentralState::PoweredOn) {
                return Ok(adapter);
            }
            if fallback.is_none() {
                fallback = Some((adapter, state));
            }
        }

        let (adapter, state) = fallback.expect("adapters verified non-empty");
        if state == Some(CentralState::PoweredOff) {
            return Err(HwError::backend_with_hint(
                "ble",
                "Bluetooth adapter is powered off",
                "Turn on Bluetooth in system settings and retry.",
            ));
        }
        Ok(adapter)
    }
}

impl Default for BtleplugTransport {
    fn default() -> Self {
        Self::new()
    }
}

/// Wrapper around a `btleplug::platform::Peripheral`.
pub struct BtleplugPeripheralHandle {
    peripheral: Peripheral,
}

impl BtleplugPeripheralHandle {
    fn new(peripheral: Peripheral) -> Self {
        Self { peripheral }
    }

    fn find_characteristic(
        &self,
        service_uuid: Uuid,
        char_uuid: Uuid,
    ) -> HwResult<btleplug::api::Characteristic> {
        self.peripheral
            .characteristics()
            .into_iter()
            .find(|c| c.service_uuid == service_uuid && c.uuid == char_uuid)
            .ok_or_else(|| {
                HwError::not_found_with_hint(
                    format!("GATT characteristic '{char_uuid}' not found in service '{service_uuid}'"),
                    "Run `hwctl ble info <target>` to inspect available characteristics.",
                )
            })
    }
}

#[async_trait]
impl BlePeripheralHandle for BtleplugPeripheralHandle {
    async fn device_info(&self) -> HwResult<BleDeviceInfo> {
        peripheral_to_device_info(&self.peripheral).await
    }

    async fn is_connected(&self) -> HwResult<bool> {
        self.peripheral
            .is_connected()
            .await
            .map_err(|e| map_btleplug_error("ble.is_connected", e))
    }

    async fn connect(&self, timeout: Duration) -> HwResult<()> {
        self.peripheral
            .connect_with_timeout(timeout)
            .await
            .map_err(|e| map_btleplug_error("ble.connect", e))
    }

    async fn disconnect(&self) -> HwResult<()> {
        const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
        tokio::time::timeout(CLEANUP_TIMEOUT, self.peripheral.disconnect())
            .await
            .map_err(|_| HwError::timeout("ble.disconnect", duration_to_ms(CLEANUP_TIMEOUT)))?
            .map_err(|e| map_btleplug_error("ble.disconnect", e))
    }

    async fn discover_services(&self, timeout: Duration) -> HwResult<()> {
        self.peripheral
            .discover_services_with_timeout(timeout)
            .await
            .map_err(|e| map_btleplug_error("ble.discover_services", e))
    }

    fn services(&self) -> Vec<BleRawService> {
        self.peripheral
            .services()
            .into_iter()
            .map(|svc| {
                let characteristics = svc
                    .characteristics
                    .into_iter()
                    .map(|ch| BleRawCharacteristic {
                        uuid: ch.uuid,
                        service_uuid: ch.service_uuid,
                        properties: char_prop_flags_to_strings(ch.properties),
                    })
                    .collect();
                BleRawService {
                    uuid: svc.uuid,
                    primary: svc.primary,
                    characteristics,
                }
            })
            .collect()
    }

    async fn read(
        &self,
        service_uuid: Uuid,
        char_uuid: Uuid,
        timeout: Duration,
    ) -> HwResult<Vec<u8>> {
        let ch = self.find_characteristic(service_uuid, char_uuid)?;
        let timeout_ms = duration_to_ms(timeout);
        tokio::time::timeout(timeout, self.peripheral.read(&ch))
            .await
            .map_err(|_| HwError::timeout("ble.read", timeout_ms))?
            .map_err(|e| map_btleplug_error("ble.read", e))
    }

    async fn write(
        &self,
        service_uuid: Uuid,
        char_uuid: Uuid,
        payload: &[u8],
        without_response: bool,
        timeout: Duration,
    ) -> HwResult<()> {
        let ch = self.find_characteristic(service_uuid, char_uuid)?;
        let write_type = if without_response {
            WriteType::WithoutResponse
        } else {
            WriteType::WithResponse
        };
        let timeout_ms = duration_to_ms(timeout);
        tokio::time::timeout(timeout, self.peripheral.write(&ch, payload, write_type))
            .await
            .map_err(|_| HwError::timeout("ble.write", timeout_ms))?
            .map_err(|e| map_btleplug_error("ble.write", e))
    }

    async fn notifications(&self) -> HwResult<BleNotificationStream> {
        let stream = self
            .peripheral
            .notifications()
            .await
            .map_err(|e| map_btleplug_error("ble.notifications", e))?;
        let mapped = stream.map(|n| BleRawNotification {
            service_uuid: n.service_uuid,
            char_uuid: n.uuid,
            value: n.value,
        });
        Ok(Box::pin(mapped))
    }

    async fn subscribe(
        &self,
        service_uuid: Uuid,
        char_uuid: Uuid,
        timeout: Duration,
    ) -> HwResult<()> {
        let ch = self.find_characteristic(service_uuid, char_uuid)?;
        let timeout_ms = duration_to_ms(timeout);
        tokio::time::timeout(timeout, self.peripheral.subscribe(&ch))
            .await
            .map_err(|_| HwError::timeout("ble.subscribe", timeout_ms))?
            .map_err(|e| map_btleplug_error("ble.subscribe", e))
    }

    async fn unsubscribe(&self, service_uuid: Uuid, char_uuid: Uuid) -> HwResult<()> {
        const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
        let ch = self.find_characteristic(service_uuid, char_uuid)?;
        tokio::time::timeout(CLEANUP_TIMEOUT, self.peripheral.unsubscribe(&ch))
            .await
            .map_err(|_| HwError::timeout("ble.unsubscribe", duration_to_ms(CLEANUP_TIMEOUT)))?
            .map_err(|e| map_btleplug_error("ble.unsubscribe", e))
    }
}

#[async_trait]
impl BleTransport for BtleplugTransport {
    type Peripheral = BtleplugPeripheralHandle;

    async fn list_adapters(&self) -> HwResult<Vec<BleAdapterInfo>> {
        let manager = match self.manager().await {
            Ok(m) => m,
            Err(HwError::NotFound { .. }) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };

        let adapters = match manager.adapters().await {
            Ok(list) => list,
            Err(btleplug::Error::NoAdapterAvailable) => return Ok(Vec::new()),
            Err(e) => return Err(map_btleplug_error("ble.adapters", e)),
        };

        let mut out = Vec::with_capacity(adapters.len());
        for (idx, adapter) in adapters.into_iter().enumerate() {
            let raw_info = adapter.adapter_info().await.unwrap_or_default();
            let address = adapter.adapter_address().await.ok().flatten();
            let powered = match adapter.adapter_state().await.ok() {
                Some(CentralState::PoweredOn) => Some(true),
                Some(CentralState::PoweredOff) => Some(false),
                _ => None,
            };

            let id = match address {
                Some(addr) if addr != BDAddr::default() => format!("ble-adapter:{addr:x}"),
                _ => format!("ble-adapter:{idx}"),
            };
            let name = if raw_info.trim().is_empty() {
                format!("Bluetooth Adapter {idx}")
            } else {
                raw_info.trim().to_string()
            };

            out.push(BleAdapterInfo { id, name, powered });
        }

        Ok(out)
    }

    async fn scan(
        &self,
        duration: Duration,
        service_uuid: Option<Uuid>,
    ) -> HwResult<Vec<BleDeviceInfo>> {
        let adapter = self.select_adapter().await?;
        let filter = ScanFilter {
            services: service_uuid.into_iter().collect(),
        };

        adapter
            .start_scan(filter)
            .await
            .map_err(|e| map_btleplug_error("ble.scan", e))?;

        tokio::time::sleep(duration).await;

        let _ = adapter.stop_scan().await;

        let peripherals = adapter
            .peripherals()
            .await
            .map_err(|e| map_btleplug_error("ble.scan", e))?;

        let mut devices = Vec::with_capacity(peripherals.len());
        for peripheral in peripherals {
            if let Ok(info) = peripheral_to_device_info(&peripheral).await {
                devices.push(info);
            }
        }
        Ok(devices)
    }

    async fn known_peripherals(&self) -> HwResult<Vec<Self::Peripheral>> {
        let adapter = self.select_adapter().await?;
        let peripherals = adapter
            .peripherals()
            .await
            .map_err(|e| map_btleplug_error("ble.peripherals", e))?;
        Ok(peripherals
            .into_iter()
            .map(BtleplugPeripheralHandle::new)
            .collect())
    }

    async fn discover_peripherals(
        &self,
        duration: Duration,
        early_match_address: Option<&str>,
    ) -> HwResult<Vec<Self::Peripheral>> {
        let adapter = self.select_adapter().await?;

        let mut events = if early_match_address.is_some() {
            adapter.events().await.ok()
        } else {
            None
        };

        adapter
            .start_scan(ScanFilter::default())
            .await
            .map_err(|e| map_btleplug_error("ble.scan", e))?;

        let deadline = Instant::now() + duration;
        if let (Some(target_addr), Some(ref mut stream)) = (early_match_address, &mut events) {
            while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                if remaining.is_zero() {
                    break;
                }
                match tokio::time::timeout(remaining, stream.next()).await {
                    Ok(Some(
                        CentralEvent::DeviceDiscovered(pid) | CentralEvent::DeviceUpdated(pid),
                    )) => {
                        if let Ok(p) = adapter.peripheral(&pid).await {
                            let p_addr = peripheral_address_string(&p, None);
                            if p_addr.eq_ignore_ascii_case(target_addr) {
                                break;
                            }
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        } else {
            tokio::time::sleep(duration).await;
        }

        let _ = adapter.stop_scan().await;

        let peripherals = adapter
            .peripherals()
            .await
            .map_err(|e| map_btleplug_error("ble.peripherals", e))?;

        Ok(peripherals
            .into_iter()
            .map(BtleplugPeripheralHandle::new)
            .collect())
    }
}

fn peripheral_address_string(
    peripheral: &Peripheral,
    props: Option<&btleplug::api::PeripheralProperties>,
) -> String {
    let addr = props.map(|p| p.address).unwrap_or_else(|| peripheral.address());
    if addr != BDAddr::default() {
        format!("{addr:x}")
    } else {
        peripheral.id().to_string().trim().to_ascii_lowercase()
    }
}

async fn peripheral_to_device_info(peripheral: &Peripheral) -> HwResult<BleDeviceInfo> {
    let props = peripheral
        .properties()
        .await
        .map_err(|e| map_btleplug_error("ble.properties", e))?;

    let address = peripheral_address_string(peripheral, props.as_ref());
    let id = DeviceSummary::canonical_id(DeviceKind::Ble, &address);

    let (name, rssi, services, manufacturer_data) = match props {
        Some(p) => {
            let name = p
                .local_name
                .filter(|s| !s.trim().is_empty())
                .or_else(|| p.advertisement_name.filter(|s| !s.trim().is_empty()));

            let services: Vec<String> = p
                .services
                .into_iter()
                .map(|u| u.to_string().to_ascii_lowercase())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();

            let manufacturer_data: BTreeMap<u16, String> = p
                .manufacturer_data
                .into_iter()
                .map(|(company_id, bytes)| (company_id, hex::encode(bytes)))
                .collect();

            (name, p.rssi, services, manufacturer_data)
        }
        None => (None, None, Vec::new(), BTreeMap::new()),
    };

    Ok(BleDeviceInfo {
        id,
        address,
        name,
        rssi,
        connectable: None,
        services,
        manufacturer_data,
    })
}

fn duration_to_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn map_btleplug_error(op: &str, err: btleplug::Error) -> HwError {
    match err {
        btleplug::Error::NoAdapterAvailable => HwError::not_found_with_hint(
            "no Bluetooth LE adapter available",
            "Ensure Bluetooth hardware is present and enabled.",
        ),
        btleplug::Error::DeviceNotFound => HwError::not_found_with_hint(
            format!("{op}: BLE device not found"),
            "Run `hwctl ble scan` to discover nearby BLE devices.",
        ),
        btleplug::Error::NoSuchCharacteristic | btleplug::Error::UnexpectedCharacteristic => {
            HwError::not_found_with_hint(
                format!("{op}: GATT characteristic not found"),
                "Run `hwctl ble info <target>` to inspect available GATT characteristics.",
            )
        }
        btleplug::Error::PermissionDenied => HwError::backend_with_hint(
            "ble",
            format!("{op}: Bluetooth permission denied"),
            "Grant Bluetooth permissions to this process or enable Bluetooth access in OS settings.",
        ),
        btleplug::Error::NotConnected => HwError::backend_with_hint(
            "ble",
            format!("{op}: BLE peripheral is not connected"),
            "Ensure the peripheral is powered on, advertising, and within range.",
        ),
        btleplug::Error::NotSupported(msg) => HwError::unsupported(msg, None),
        btleplug::Error::TimedOut(d) => HwError::timeout(op, duration_to_ms(d)),
        other => HwError::backend("ble", format!("{op}: {other}")),
    }
}
