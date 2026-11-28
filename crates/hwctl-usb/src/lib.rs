//! Pure-Rust USB enumeration, descriptor inspection, bus topology, and
//! safety-gated transfer backend for `hwctl` (Slice S3).
//!
//! Built on [`nusb`] with zero native `libusb` DLL dependencies on Windows.

pub mod backend;
pub mod mock;
pub mod nusb_transport;

pub use backend::{
    assign_canonical_ids, build_device_tree, enrich_device_info, parse_bm_request_type,
    ControlDirection, ControlSetup, NusbBackend, UsbTransport,
};
pub use hwctl_core::traits::UsbBackend;
pub use mock::{MockControlCall, MockReadCall, MockUsbDevice, MockUsbTransport, MockWriteCall};
pub use nusb_transport::NusbTransport;
