//! Shared models, JSON output envelope, device resolution, safety rails,
//! sensor payload parsers, hardware registries, alias configuration, and
//! backend traits for `hwctl`.

pub mod config;
pub mod device;
pub mod envelope;
pub mod registry;
pub mod safety;
pub mod sensor;
pub mod traits;

pub use config::{default_config_path, DefaultSettings, HwConfig};
pub use device::{
    expand_alias, resolve_device, resolve_device_for_kind, DeviceKind, DeviceSelector,
    DeviceSummary,
};
pub use envelope::{exit_codes, Envelope, ErrorBody, HwError, HwResult, ENVELOPE_VERSION};
pub use registry::{
    bluetooth_base_uuid, decode_gatt_value, known_usb_devices, lookup_gatt_characteristic,
    lookup_gatt_service, lookup_usb_device, lookup_usb_vendor, normalize_gatt_uuid,
    resolve_gatt_uuid, DecodedGattValue, GattEntry, GattKind, KnownUsbDevice, UsbDeviceCategory,
};
pub use safety::{
    check_protected_tunnel_names, decode_base64_bytes, decode_hex_bytes, format_payload_preview,
    usb_class_name, validate_timeout_ms, ActionPreview, ApplyMode, SafetyCheck, UsbClassDescriptor,
    UsbSafetyPolicy, BLOCKED_NETWORK_KEYWORDS, DEFAULT_BLE_SUBSCRIBE_TIMEOUT_MS,
    DEFAULT_BLE_TIMEOUT_MS, DEFAULT_FLASH_TIMEOUT_MS, DEFAULT_IO_TIMEOUT_MS, MAX_TIMEOUT_MS,
    PROTECTED_TUNNEL_KEYWORDS,
};
pub use sensor::{parse_sensor_payload, ParseMode, ParsedSensorPayload, SensorReading};
pub use traits::{BleBackend, PrinterBackend, SerialBackend, UsbBackend};
