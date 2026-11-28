//! Serial port discovery, bounded sensor reading, gated write/query/reset,
//! and board flashing backend (`hwctl-serial`, Slice S2).

pub mod backend;
pub mod flash;
pub mod transport;

pub use backend::{enrich_port_info, SerialPortBackend};
pub use flash::{
    build_flash_plan, compute_file_sha256, detect_all_flash_tools, detect_uf2_drives,
    detect_uf2_drives_in, execute_flash_plan, flash_uf2_to_dir, inspect_uf2_dir,
    run_process_bounded, CommandOutput, FlashEnvironment, SystemFlashEnvironment, Uf2DriveInfo,
};
pub use hwctl_core::traits::SerialBackend;
pub use transport::{
    normalize_port_name, RawPortInfo, SerialStream, SerialTransport, SystemSerialTransport,
};
