//! Bluetooth LE discovery, GATT inspection, sensor reading, bounded notification
//! subscriptions, and preview-gated writes for `hwctl`.

pub mod service;
pub mod transport;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use async_trait::async_trait;
use hwctl_core::envelope::HwResult;
use hwctl_core::safety::ApplyMode;
use hwctl_core::traits::{
    BleAdapterInfo, BleDeviceDetail, BleDeviceInfo, BleReadRequest, BleReadResult, BleScanRequest,
    BleSubscribeRequest, BleSubscribeResult, BleWriteRequest, BleWriteResult,
};

pub use hwctl_core::traits::BleBackend;
pub use service::{
    build_write_preview, enrich_services, filter_and_sort_devices, BleService,
    MAX_SUBSCRIPTION_NOTIFICATIONS,
};
pub use transport::{
    char_prop_flags_to_strings, BleNotificationStream, BlePeripheralHandle, BleRawCharacteristic,
    BleRawNotification, BleRawService, BleTransport, BtleplugPeripheralHandle, BtleplugTransport,
};

/// Production [`BleBackend`] backed by `btleplug` (WinRT on Windows, CoreBluetooth on macOS,
/// BlueZ on Linux).
pub struct BtleplugBackend {
    inner: BleService<BtleplugTransport>,
}

impl BtleplugBackend {
    /// Create a new `BtleplugBackend` with no pre-configured aliases.
    pub fn new() -> Self {
        Self {
            inner: BleService::new(BtleplugTransport::new()),
        }
    }

    /// Create a new `BtleplugBackend` with user-configured device aliases.
    pub fn with_aliases(aliases: BTreeMap<String, String>) -> Self {
        Self {
            inner: BleService::with_aliases(BtleplugTransport::new(), aliases),
        }
    }
}

impl Default for BtleplugBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl BleBackend for BtleplugBackend {
    async fn list_adapters(&self) -> HwResult<Vec<BleAdapterInfo>> {
        self.inner.list_adapters().await
    }

    async fn scan(&self, req: &BleScanRequest) -> HwResult<Vec<BleDeviceInfo>> {
        self.inner.scan(req).await
    }

    async fn device_info(&self, target: &str, timeout_ms: u64) -> HwResult<BleDeviceDetail> {
        self.inner.device_info(target, timeout_ms).await
    }

    async fn read_characteristic(&self, req: &BleReadRequest) -> HwResult<BleReadResult> {
        self.inner.read_characteristic(req).await
    }

    async fn subscribe(&self, req: &BleSubscribeRequest) -> HwResult<BleSubscribeResult> {
        self.inner.subscribe(req).await
    }

    async fn write_characteristic(
        &self,
        req: &BleWriteRequest,
        mode: ApplyMode,
    ) -> HwResult<BleWriteResult> {
        self.inner.write_characteristic(req, mode).await
    }
}
