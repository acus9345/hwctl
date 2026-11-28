//! Transport-agnostic BLE backend service logic: filtering, selector resolution,
//! GATT registry enrichment, sensor decoding, bounded notifications, and dry-run gating.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::StreamExt;
use hwctl_core::device::{
    expand_alias, resolve_device_for_kind, DeviceKind, DeviceSelector, DeviceSummary,
};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::registry::{
    decode_gatt_value, lookup_gatt_characteristic, lookup_gatt_service, normalize_gatt_uuid,
    resolve_gatt_uuid,
};
use hwctl_core::safety::{format_payload_preview, validate_timeout_ms, ActionPreview, ApplyMode, SafetyCheck};
use hwctl_core::traits::{
    BleAdapterInfo, BleBackend, BleCharacteristicInfo, BleDeviceDetail, BleDeviceInfo,
    BleNotification, BleReadRequest, BleReadResult, BleScanRequest, BleServiceInfo,
    BleSubscribeRequest, BleSubscribeResult, BleWriteRequest, BleWriteResult,
};
use serde_json::json;
use uuid::Uuid;

use crate::transport::{BlePeripheralHandle, BleRawCharacteristic, BleRawService, BleTransport};

/// Hard upper cap on notifications buffered in a single `ble subscribe` call
/// when `max_count == 0` (time-bounded mode).
pub const MAX_SUBSCRIPTION_NOTIFICATIONS: usize = 10_000;

/// Maximum portion of an operation timeout spent scanning to locate a peripheral.
const MAX_DISCOVERY_SCAN_MS: u64 = 3_000;

/// Transport-agnostic implementation of [`BleBackend`].
///
/// Used both by [`crate::BtleplugBackend`] (with [`crate::BtleplugTransport`]) and
/// by unit tests with mock transports.
pub struct BleService<T: BleTransport> {
    transport: T,
    aliases: BTreeMap<String, String>,
}

impl<T: BleTransport> BleService<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            aliases: BTreeMap::new(),
        }
    }

    pub fn with_aliases(transport: T, aliases: BTreeMap<String, String>) -> Self {
        Self { transport, aliases }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    async fn find_peripheral(
        &self,
        target: &str,
        deadline: Instant,
        timeout_ms: u64,
        op_name: &str,
    ) -> HwResult<(BleDeviceInfo, T::Peripheral)> {
        let expanded = validate_ble_target_selector(target, &self.aliases)?;
        let parsed = DeviceSelector::parse(&expanded);
        let early_addr = extract_mac_address(&parsed.query);
        let lookup_selector = early_addr
            .as_deref()
            .map(|mac| DeviceSummary::canonical_id(DeviceKind::Ble, mac))
            .unwrap_or(expanded);

        // First check already-known/cached peripherals to avoid unnecessary scanning.
        let known = self.transport.known_peripherals().await?;
        if !known.is_empty() {
            let known_pairs = collect_device_pairs(known).await;
            let summaries: Vec<DeviceSummary> = known_pairs
                .iter()
                .map(|(info, _)| info.to_device_summary())
                .collect();

            match resolve_device_for_kind(
                &lookup_selector,
                DeviceKind::Ble,
                &summaries,
                &self.aliases,
            ) {
                Ok(matched) => {
                    let matched_id = matched.id.clone();
                    if let Some(pair) = known_pairs
                        .into_iter()
                        .find(|(info, _)| info.id == matched_id)
                    {
                        return Ok(pair);
                    }
                }
                Err(err @ HwError::AmbiguousDevice { .. }) => return Err(err),
                Err(_) => {}
            }
        }

        // Not found in cache: run a bounded discovery scan within the remaining deadline.
        let remaining = remaining_duration(deadline, op_name, timeout_ms)?;
        let scan_budget = compute_discovery_budget(remaining);
        let discovered = self
            .transport
            .discover_peripherals(scan_budget, early_addr.as_deref())
            .await?;

        let pairs = collect_device_pairs(discovered).await;
        let summaries: Vec<DeviceSummary> = pairs
            .iter()
            .map(|(info, _)| info.to_device_summary())
            .collect();

        let matched =
            resolve_device_for_kind(&lookup_selector, DeviceKind::Ble, &summaries, &self.aliases)?;
        let matched_id = matched.id.clone();

        pairs
            .into_iter()
            .find(|(info, _)| info.id == matched_id)
            .ok_or_else(|| {
                HwError::not_found_with_hint(
                    format!("BLE device '{target}' disappeared during discovery"),
                    "Run `hwctl ble scan` to inspect nearby BLE devices.",
                )
            })
    }

    async fn connect_and_discover(
        &self,
        peripheral: &T::Peripheral,
        deadline: Instant,
        timeout_ms: u64,
        op_name: &str,
    ) -> HwResult<bool> {
        let was_connected = peripheral.is_connected().await.unwrap_or(false);
        if !was_connected {
            let connect_timeout = remaining_duration(deadline, op_name, timeout_ms)?;
            peripheral.connect(connect_timeout).await?;
        }

        let discover_timeout = match remaining_duration(deadline, op_name, timeout_ms) {
            Ok(d) => d,
            Err(err) => {
                if !was_connected {
                    let _ = peripheral.disconnect().await;
                }
                return Err(err);
            }
        };

        if let Err(err) = peripheral.discover_services(discover_timeout).await {
            if !was_connected {
                let _ = peripheral.disconnect().await;
            }
            return Err(err);
        }

        Ok(was_connected)
    }
}

#[async_trait]
impl<T: BleTransport> BleBackend for BleService<T> {
    async fn list_adapters(&self) -> HwResult<Vec<BleAdapterInfo>> {
        self.transport.list_adapters().await
    }

    async fn scan(&self, req: &BleScanRequest) -> HwResult<Vec<BleDeviceInfo>> {
        let duration = validate_timeout_ms(req.timeout_ms)?;

        let canonical_service = match req.service_filter.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(resolve_gatt_uuid(s)?),
            _ => None,
        };
        let service_uuid = match canonical_service.as_deref() {
            Some(s) => Some(Uuid::parse_str(s).map_err(|e| {
                HwError::invalid_input(format!("invalid canonical service UUID '{s}': {e}"))
            })?),
            None => None,
        };

        let raw_devices = self.transport.scan(duration, service_uuid).await?;
        Ok(filter_and_sort_devices(
            raw_devices,
            req.name_filter.as_deref(),
            canonical_service.as_deref(),
        ))
    }

    async fn device_info(&self, target: &str, timeout_ms: u64) -> HwResult<BleDeviceDetail> {
        let duration = validate_timeout_ms(timeout_ms)?;
        let deadline = Instant::now() + duration;

        let (device, peripheral) = self
            .find_peripheral(target, deadline, timeout_ms, "ble.info")
            .await?;
        let was_connected = self
            .connect_and_discover(&peripheral, deadline, timeout_ms, "ble.info")
            .await?;

        let raw_services = peripheral.services();
        let services = enrich_services(&raw_services);

        if !was_connected {
            let _ = peripheral.disconnect().await;
        }

        Ok(BleDeviceDetail { device, services })
    }

    async fn read_characteristic(&self, req: &BleReadRequest) -> HwResult<BleReadResult> {
        let duration = validate_timeout_ms(req.timeout_ms)?;
        let canonical_uuid = resolve_gatt_uuid(&req.characteristic)?;
        let deadline = Instant::now() + duration;

        let (device, peripheral) = self
            .find_peripheral(&req.target, deadline, req.timeout_ms, "ble.read")
            .await?;
        let was_connected = self
            .connect_and_discover(&peripheral, deadline, req.timeout_ms, "ble.read")
            .await?;

        let result = async {
            let raw_services = peripheral.services();
            let target_char = resolve_raw_characteristic(
                &raw_services,
                &device.id,
                &req.characteristic,
                &canonical_uuid,
                &["read"],
            )?;

            let read_timeout = remaining_duration(deadline, "ble.read", req.timeout_ms)?;
            let bytes = peripheral
                .read(target_char.service_uuid, target_char.uuid, read_timeout)
                .await?;

            let value = decode_gatt_value(&canonical_uuid, &bytes);
            Ok(BleReadResult {
                target: device.id.clone(),
                characteristic: canonical_uuid,
                value,
            })
        }
        .await;

        if !was_connected {
            let _ = peripheral.disconnect().await;
        }

        result
    }

    async fn subscribe(&self, req: &BleSubscribeRequest) -> HwResult<BleSubscribeResult> {
        let duration = validate_timeout_ms(req.timeout_ms)?;
        let canonical_uuid = resolve_gatt_uuid(&req.characteristic)?;
        let deadline = Instant::now() + duration;

        let (device, peripheral) = self
            .find_peripheral(&req.target, deadline, req.timeout_ms, "ble.subscribe")
            .await?;
        let was_connected = self
            .connect_and_discover(&peripheral, deadline, req.timeout_ms, "ble.subscribe")
            .await?;

        let result = async {
            let raw_services = peripheral.services();
            let target_char = resolve_raw_characteristic(
                &raw_services,
                &device.id,
                &req.characteristic,
                &canonical_uuid,
                &["notify", "indicate"],
            )?;

            // Acquire notification stream BEFORE subscribing so immediate events are not missed.
            let mut stream = peripheral.notifications().await?;

            let sub_timeout = remaining_duration(deadline, "ble.subscribe", req.timeout_ms)?;
            peripheral
                .subscribe(target_char.service_uuid, target_char.uuid, sub_timeout)
                .await?;

            let started = Instant::now();
            let mut notifications = Vec::new();
            let stopped_reason;

            loop {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    stopped_reason = "timeout".to_string();
                    break;
                };
                if remaining.is_zero() {
                    stopped_reason = "timeout".to_string();
                    break;
                }

                match tokio::time::timeout(remaining, stream.next()).await {
                    Ok(Some(event)) => {
                        if event.char_uuid != target_char.uuid {
                            continue;
                        }
                        let elapsed_ms = u64::try_from(started.elapsed().as_millis())
                            .unwrap_or(u64::MAX);
                        let value = decode_gatt_value(&canonical_uuid, &event.value);
                        notifications.push(BleNotification {
                            index: notifications.len(),
                            elapsed_ms,
                            value,
                        });

                        if req.max_count > 0 && notifications.len() >= req.max_count {
                            stopped_reason = "count_reached".to_string();
                            break;
                        }
                        if notifications.len() >= MAX_SUBSCRIPTION_NOTIFICATIONS {
                            stopped_reason = "max_buffer_reached".to_string();
                            break;
                        }
                    }
                    Ok(None) => {
                        stopped_reason = "stream_ended".to_string();
                        break;
                    }
                    Err(_) => {
                        stopped_reason = "timeout".to_string();
                        break;
                    }
                }
            }

            let _ = peripheral
                .unsubscribe(target_char.service_uuid, target_char.uuid)
                .await;

            Ok(BleSubscribeResult {
                target: device.id.clone(),
                characteristic: canonical_uuid,
                notifications,
                stopped_reason,
            })
        }
        .await;

        if !was_connected {
            let _ = peripheral.disconnect().await;
        }

        result
    }

    async fn write_characteristic(
        &self,
        req: &BleWriteRequest,
        mode: ApplyMode,
    ) -> HwResult<BleWriteResult> {
        let duration = validate_timeout_ms(req.timeout_ms)?;
        let expanded_target = validate_ble_target_selector(&req.target, &self.aliases)?;
        let canonical_uuid = resolve_gatt_uuid(&req.characteristic)?;

        if mode.is_dry_run() {
            let preview_target = format_preview_target(&expanded_target);
            let preview = build_write_preview(
                &preview_target,
                &canonical_uuid,
                &req.payload,
                req.without_response,
                req.timeout_ms,
            );
            return Ok(BleWriteResult {
                dry_run: true,
                target: preview_target,
                characteristic: canonical_uuid,
                bytes_written: 0,
                without_response: req.without_response,
                preview: Some(preview),
            });
        }

        let deadline = Instant::now() + duration;
        let (device, peripheral) = self
            .find_peripheral(&req.target, deadline, req.timeout_ms, "ble.write")
            .await?;
        let was_connected = self
            .connect_and_discover(&peripheral, deadline, req.timeout_ms, "ble.write")
            .await?;

        let required_props: &[&str] = if req.without_response {
            &["write_without_response"]
        } else {
            &["write"]
        };

        let result = async {
            let raw_services = peripheral.services();
            let target_char = resolve_raw_characteristic(
                &raw_services,
                &device.id,
                &req.characteristic,
                &canonical_uuid,
                required_props,
            )?;

            let write_timeout = remaining_duration(deadline, "ble.write", req.timeout_ms)?;
            peripheral
                .write(
                    target_char.service_uuid,
                    target_char.uuid,
                    &req.payload,
                    req.without_response,
                    write_timeout,
                )
                .await?;

            Ok(BleWriteResult {
                dry_run: false,
                target: device.id.clone(),
                characteristic: canonical_uuid,
                bytes_written: req.payload.len(),
                without_response: req.without_response,
                preview: None,
            })
        }
        .await;

        if !was_connected {
            let _ = peripheral.disconnect().await;
        }

        result
    }
}

/// Filter discovered BLE peripherals by optional name substring and canonical service UUID,
/// deduplicate by canonical `id`, and sort deterministically (strongest RSSI first).
pub fn filter_and_sort_devices(
    devices: Vec<BleDeviceInfo>,
    name_filter: Option<&str>,
    canonical_service_filter: Option<&str>,
) -> Vec<BleDeviceInfo> {
    let name_needle = name_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let service_needle = canonical_service_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_gatt_uuid(s).unwrap_or_else(|| s.to_ascii_lowercase()));

    let mut deduped: HashMap<String, BleDeviceInfo> = HashMap::new();
    for dev in devices {
        if let Some(ref needle) = name_needle {
            let matches_name = dev
                .name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains(needle));
            if !matches_name {
                continue;
            }
        }

        if let Some(ref svc_needle) = service_needle {
            let matches_service = dev.services.iter().any(|s| {
                normalize_gatt_uuid(s)
                    .unwrap_or_else(|| s.trim().to_ascii_lowercase())
                    == *svc_needle
            });
            if !matches_service {
                continue;
            }
        }

        let key = dev.id.to_ascii_lowercase();
        match deduped.get(&key) {
            Some(existing) if !should_replace_device(existing, &dev) => {}
            _ => {
                deduped.insert(key, dev);
            }
        }
    }

    let mut out: Vec<BleDeviceInfo> = deduped.into_values().collect();
    out.sort_by(|a, b| {
        // Strongest RSSI first (higher i16 first; None last).
        let rssi_ord = match (a.rssi, b.rssi) {
            (Some(ra), Some(rb)) => rb.cmp(&ra),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        if rssi_ord != std::cmp::Ordering::Equal {
            return rssi_ord;
        }

        let name_ord = match (&a.name, &b.name) {
            (Some(na), Some(nb)) => na.to_ascii_lowercase().cmp(&nb.to_ascii_lowercase()),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        if name_ord != std::cmp::Ordering::Equal {
            return name_ord;
        }

        a.id.cmp(&b.id)
    });
    out
}

fn should_replace_device(existing: &BleDeviceInfo, candidate: &BleDeviceInfo) -> bool {
    let existing_score = device_richness_score(existing);
    let candidate_score = device_richness_score(candidate);
    if candidate_score != existing_score {
        return candidate_score > existing_score;
    }
    match (existing.rssi, candidate.rssi) {
        (Some(e), Some(c)) => c > e,
        (None, Some(_)) => true,
        _ => false,
    }
}

fn device_richness_score(dev: &BleDeviceInfo) -> usize {
    usize::from(dev.name.is_some()) * 4
        + dev.services.len() * 2
        + dev.manufacturer_data.len()
        + usize::from(dev.rssi.is_some())
}

/// Convert raw GATT services into registry-enriched, deterministically sorted [`BleServiceInfo`]s.
pub fn enrich_services(raw: &[BleRawService]) -> Vec<BleServiceInfo> {
    let mut services: Vec<BleServiceInfo> = raw
        .iter()
        .map(|svc| {
            let svc_uuid = svc.uuid.to_string().to_ascii_lowercase();
            let svc_name = lookup_gatt_service(&svc_uuid).map(|e| e.name.to_string());

            let mut characteristics: Vec<BleCharacteristicInfo> = svc
                .characteristics
                .iter()
                .map(|ch| {
                    let ch_uuid = ch.uuid.to_string().to_ascii_lowercase();
                    let ch_name = lookup_gatt_characteristic(&ch_uuid).map(|e| e.name.to_string());
                    BleCharacteristicInfo {
                        uuid: ch_uuid,
                        name: ch_name,
                        properties: ch.properties.clone(),
                    }
                })
                .collect();
            characteristics.sort_by(|a, b| a.uuid.cmp(&b.uuid));

            BleServiceInfo {
                uuid: svc_uuid,
                name: svc_name,
                primary: svc.primary,
                characteristics,
            }
        })
        .collect();

    services.sort_by(|a, b| a.uuid.cmp(&b.uuid));
    services
}

/// Build the structured dry-run [`ActionPreview`] for `ble write`.
pub fn build_write_preview(
    target: &str,
    canonical_char_uuid: &str,
    payload: &[u8],
    without_response: bool,
    timeout_ms: u64,
) -> ActionPreview {
    let char_name = lookup_gatt_characteristic(canonical_char_uuid).map(|e| e.name);
    let char_label = match char_name {
        Some(name) => format!("{canonical_char_uuid} ({name})"),
        None => canonical_char_uuid.to_string(),
    };
    let mode_label = if without_response {
        "write_without_response"
    } else {
        "write_with_response"
    };

    let summary = format!(
        "Write {} bytes to BLE characteristic {} on '{}' ({})",
        payload.len(),
        char_label,
        target,
        mode_label
    );

    let mut preview = ActionPreview::new("ble.write", target, summary)
        .with_bytes_len(payload.len())
        .with_payload_preview(format_payload_preview(payload, 64))
        .with_check(SafetyCheck::fail(
            "apply_gate",
            "dry-run mode active; pass --apply to write to BLE characteristic",
        ))
        .with_check(SafetyCheck::pass("characteristic_uuid", char_label))
        .with_check(SafetyCheck::pass("write_mode", mode_label))
        .with_check(SafetyCheck::pass(
            "timeout_bounds",
            format!("{timeout_ms}ms within allowed limit"),
        ))
        .with_detail("characteristic_uuid", json!(canonical_char_uuid))
        .with_detail("without_response", json!(without_response))
        .with_detail("payload_hex", json!(hex::encode(payload)))
        .with_detail("timeout_ms", json!(timeout_ms));

    if let Some(name) = char_name {
        preview = preview.with_detail("characteristic_name", json!(name));
    }
    if payload.len() > 512 {
        preview = preview.with_check(SafetyCheck::fail(
            "gatt_payload_limit",
            format!(
                "payload length ({} bytes) exceeds standard BLE GATT maximum attribute length (512 bytes)",
                payload.len()
            ),
        ));
    }

    preview
}

fn validate_ble_target_selector(
    target: &str,
    aliases: &BTreeMap<String, String>,
) -> HwResult<String> {
    let expanded = expand_alias(target, aliases)?;
    let parsed = DeviceSelector::parse(&expanded);
    if let Some(kind) = parsed.kind_filter {
        if kind != DeviceKind::Ble {
            return Err(HwError::invalid_input_with_hint(
                format!("selector '{target}' targets kind '{kind}', expected 'ble'"),
                "Use a 'ble:...' selector, MAC address, device name, or BLE alias.",
            ));
        }
    }
    if parsed.query.trim().is_empty() {
        return Err(HwError::invalid_input("BLE target selector cannot be empty"));
    }
    Ok(expanded)
}

fn format_preview_target(expanded_target: &str) -> String {
    let parsed = DeviceSelector::parse(expanded_target);
    if let Some(mac) = extract_mac_address(&parsed.query) {
        DeviceSummary::canonical_id(DeviceKind::Ble, &mac)
    } else if parsed.kind_filter == Some(DeviceKind::Ble) {
        DeviceSummary::canonical_id(DeviceKind::Ble, &parsed.query)
    } else {
        expanded_target.trim().to_string()
    }
}

fn extract_mac_address(s: &str) -> Option<String> {
    let trimmed = s.trim();
    let sep = if trimmed.contains(':') {
        ':'
    } else if trimmed.contains('-') {
        '-'
    } else {
        return None;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 6 {
        return None;
    }
    if !parts
        .iter()
        .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    Some(
        parts
            .into_iter()
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>()
            .join(":"),
    )
}

fn compute_discovery_budget(remaining: Duration) -> Duration {
    let cap = Duration::from_millis(MAX_DISCOVERY_SCAN_MS);
    if remaining <= Duration::from_millis(200) {
        remaining
    } else {
        let half = remaining / 2;
        half.min(cap).max(Duration::from_millis(200).min(remaining))
    }
}

fn remaining_duration(deadline: Instant, op_name: &str, timeout_ms: u64) -> HwResult<Duration> {
    match deadline.checked_duration_since(Instant::now()) {
        Some(d) if !d.is_zero() => Ok(d),
        _ => Err(HwError::timeout(op_name, timeout_ms)),
    }
}

async fn collect_device_pairs<P: BlePeripheralHandle>(
    peripherals: Vec<P>,
) -> Vec<(BleDeviceInfo, P)> {
    let mut pairs = Vec::with_capacity(peripherals.len());
    for peripheral in peripherals {
        if let Ok(info) = peripheral.device_info().await {
            pairs.push((info, peripheral));
        }
    }
    pairs
}

fn resolve_raw_characteristic<'a>(
    services: &'a [BleRawService],
    device_id: &str,
    raw_input: &str,
    canonical_uuid: &str,
    required_props: &[&str],
) -> HwResult<&'a BleRawCharacteristic> {
    let target_uuid = Uuid::parse_str(canonical_uuid).map_err(|e| {
        HwError::invalid_input(format!(
            "invalid canonical characteristic UUID '{canonical_uuid}': {e}"
        ))
    })?;

    let matches: Vec<&BleRawCharacteristic> = services
        .iter()
        .flat_map(|s| s.characteristics.iter())
        .filter(|c| c.uuid == target_uuid)
        .collect();

    if matches.is_empty() {
        return Err(HwError::not_found_with_hint(
            format!("characteristic '{raw_input}' ({canonical_uuid}) not found on '{device_id}'"),
            "Run `hwctl ble info <target>` to list available GATT services and characteristics.",
        ));
    }

    let chosen = if matches.len() == 1 {
        matches[0]
    } else {
        let prop_filtered: Vec<&BleRawCharacteristic> = matches
            .iter()
            .copied()
            .filter(|c| {
                c.properties.is_empty()
                    || required_props
                        .iter()
                        .any(|req| c.properties.iter().any(|p| p == req))
            })
            .collect();

        if prop_filtered.len() == 1 {
            prop_filtered[0]
        } else {
            let candidates = matches
                .iter()
                .map(|c| format!("service={} char={}", c.service_uuid, c.uuid))
                .collect();
            return Err(HwError::ambiguous(raw_input, candidates));
        }
    };

    if !chosen.properties.is_empty()
        && !required_props.is_empty()
        && !required_props
            .iter()
            .any(|req| chosen.properties.iter().any(|p| p == req))
    {
        return Err(HwError::unsupported(
            format!(
                "characteristic '{canonical_uuid}' on '{device_id}' does not support {}",
                required_props.join(" or ")
            ),
            Some(format!(
                "Supported properties on this characteristic: [{}].",
                chosen.properties.join(", ")
            )),
        ));
    }

    Ok(chosen)
}
