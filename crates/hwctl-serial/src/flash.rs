//! External flasher tool detection, UF2 bootloader volume discovery,
//! `FlashPlan` preview construction (size + SHA-256), and bounded `--apply` execution.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::safety::{validate_timeout_ms, SafetyCheck};
use hwctl_core::traits::{
    BoardFamily, FlashPlan, FlashRequest, FlashResult, FlashToolKind, FlashToolStatus,
    SerialPortInfo,
};
use sha2::{Digest, Sha256};

use crate::transport::normalize_port_name;

/// Maximum bytes captured from stdout or stderr of an external flasher process (1 MiB).
const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
/// Timeout for probing `--version` on installed external flasher tools.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_millis(2_000);
/// Poll interval when waiting on an external child process.
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Metadata for a discovered UF2 bootloader mass-storage volume (`INFO_UF2.TXT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uf2DriveInfo {
    pub root: PathBuf,
    pub info_file: PathBuf,
    pub model: Option<String>,
    pub board_id: Option<String>,
    pub raw_info: String,
}

/// Output returned by executing an external flasher command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub elapsed_ms: u64,
}

/// Abstraction over host flasher tool discovery, UF2 drive enumeration, and
/// external process execution so tests can mock host tools cleanly.
pub trait FlashEnvironment: Send + Sync {
    fn detect_flash_tools(&self) -> Vec<FlashToolStatus>;

    fn resolve_tool_binary(&self, tool: FlashToolKind) -> Option<String> {
        self.detect_flash_tools()
            .into_iter()
            .find(|status| status.tool == tool && status.available)
            .and_then(|status| status.path.or(Some(status.binary)))
    }

    fn detect_uf2_drives(&self) -> Vec<Uf2DriveInfo>;

    fn run_command(&self, argv: &[String], timeout: Duration) -> HwResult<CommandOutput>;
}

/// Default host environment inspecting `PATH`, mounted volumes, and spawning OS processes.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFlashEnvironment;

struct ToolSpec {
    kind: FlashToolKind,
    primary_binary: &'static str,
    candidates: &'static [&'static str],
    version_args: &'static [&'static str],
}

const EXTERNAL_TOOL_SPECS: &[ToolSpec] = &[
    ToolSpec {
        kind: FlashToolKind::Esptool,
        primary_binary: "esptool",
        candidates: &["esptool", "esptool.py"],
        version_args: &["version"],
    },
    ToolSpec {
        kind: FlashToolKind::Avrdude,
        primary_binary: "avrdude",
        candidates: &["avrdude"],
        version_args: &["-?"],
    },
    ToolSpec {
        kind: FlashToolKind::ProbeRs,
        primary_binary: "probe-rs",
        candidates: &["probe-rs"],
        version_args: &["--version"],
    },
    ToolSpec {
        kind: FlashToolKind::ArduinoCli,
        primary_binary: "arduino-cli",
        candidates: &["arduino-cli"],
        version_args: &["version"],
    },
    ToolSpec {
        kind: FlashToolKind::DfuUtil,
        primary_binary: "dfu-util",
        candidates: &["dfu-util"],
        version_args: &["--version"],
    },
    ToolSpec {
        kind: FlashToolKind::Stm32flash,
        primary_binary: "stm32flash",
        candidates: &["stm32flash"],
        version_args: &["-h"],
    },
    ToolSpec {
        kind: FlashToolKind::Bossac,
        primary_binary: "bossac",
        candidates: &["bossac"],
        version_args: &["--help"],
    },
    ToolSpec {
        kind: FlashToolKind::Picotool,
        primary_binary: "picotool",
        candidates: &["picotool"],
        version_args: &["version"],
    },
];

impl FlashEnvironment for SystemFlashEnvironment {
    fn detect_flash_tools(&self) -> Vec<FlashToolStatus> {
        detect_all_flash_tools()
    }

    fn detect_uf2_drives(&self) -> Vec<Uf2DriveInfo> {
        detect_uf2_drives()
    }

    fn run_command(&self, argv: &[String], timeout: Duration) -> HwResult<CommandOutput> {
        run_process_bounded(argv, timeout)
    }
}

/// Probe all supported external flasher tools on `PATH` plus the built-in UF2 flasher.
pub fn detect_all_flash_tools() -> Vec<FlashToolStatus> {
    let mut results = Vec::with_capacity(EXTERNAL_TOOL_SPECS.len() + 1);
    for spec in EXTERNAL_TOOL_SPECS {
        let found = spec
            .candidates
            .iter()
            .find_map(|name| find_executable_in_path(name));
        match found {
            Some(path) => {
                let path_str = path.to_string_lossy().to_string();
                let version = probe_tool_version(&path, spec.version_args);
                results.push(FlashToolStatus {
                    tool: spec.kind,
                    binary: spec.primary_binary.to_string(),
                    available: true,
                    path: Some(path_str),
                    version,
                });
            }
            None => {
                results.push(FlashToolStatus {
                    tool: spec.kind,
                    binary: spec.primary_binary.to_string(),
                    available: false,
                    path: None,
                    version: None,
                });
            }
        }
    }

    results.push(FlashToolStatus {
        tool: FlashToolKind::Uf2,
        binary: "built-in (UF2)".to_string(),
        available: true,
        path: None,
        version: Some("built-in".to_string()),
    });

    results
}

/// Inspect a single directory to see if it is a UF2 bootloader drive containing `INFO_UF2.TXT`.
pub fn inspect_uf2_dir(dir: &Path) -> Option<Uf2DriveInfo> {
    if !dir.is_dir() {
        return None;
    }

    let direct = dir.join("INFO_UF2.TXT");
    let info_file = if direct.is_file() {
        direct
    } else {
        // Case-insensitive fallback on case-sensitive filesystems.
        let entries = fs::read_dir(dir).ok()?;
        let mut found = None;
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("INFO_UF2.TXT")
                && entry.path().is_file()
            {
                found = Some(entry.path());
                break;
            }
        }
        found?
    };

    let raw_info = fs::read_to_string(&info_file).unwrap_or_default();
    let mut model = None;
    let mut board_id = None;
    for line in raw_info.lines() {
        let trimmed = line.trim();
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Model:") {
            let val = rest.trim();
            if !val.is_empty() {
                model = Some(val.to_string());
            }
        } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Board-ID:") {
            let val = rest.trim();
            if !val.is_empty() {
                board_id = Some(val.to_string());
            }
        }
    }

    Some(Uf2DriveInfo {
        root: dir.to_path_buf(),
        info_file,
        model,
        board_id,
        raw_info,
    })
}

/// Scan an explicit list of candidate directories for UF2 bootloader volumes (`INFO_UF2.TXT`).
pub fn detect_uf2_drives_in(roots: &[PathBuf]) -> Vec<Uf2DriveInfo> {
    let mut drives: Vec<Uf2DriveInfo> = roots
        .iter()
        .filter_map(|root| inspect_uf2_dir(root))
        .collect();
    drives.sort_by(|a, b| a.root.cmp(&b.root));
    drives
}

/// Detect mounted UF2 bootloader drives on the current OS by scanning standard mount roots.
pub fn detect_uf2_drives() -> Vec<Uf2DriveInfo> {
    let mut candidates = Vec::new();

    #[cfg(windows)]
    {
        // Scan D:\ through Z:\ (skipping A:/B: floppy letters and system C:\).
        for letter in b'D'..=b'Z' {
            let drive = format!("{}:\\", letter as char);
            candidates.push(PathBuf::from(drive));
        }
    }

    #[cfg(target_os = "macos")]
    {
        collect_child_dirs(Path::new("/Volumes"), &mut candidates);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        collect_child_dirs(Path::new("/mnt"), &mut candidates);
        if let Ok(entries) = fs::read_dir("/media") {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    candidates.push(p.clone());
                    collect_child_dirs(&p, &mut candidates);
                }
            }
        }
        if let Ok(entries) = fs::read_dir("/run/media") {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    candidates.push(p.clone());
                    collect_child_dirs(&p, &mut candidates);
                }
            }
        }
    }

    detect_uf2_drives_in(&candidates)
}

#[cfg(unix)]
fn collect_child_dirs(parent: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                out.push(p);
            }
        }
    }
}

/// Compute file size in bytes and lowercase hex SHA-256 digest of a firmware file.
pub fn compute_file_sha256(path: &Path) -> HwResult<(u64, String)> {
    let meta = fs::metadata(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            HwError::not_found_with_hint(
                format!("firmware file '{}' not found", path.display()),
                "Pass a valid path to --firmware.",
            )
        } else {
            HwError::Io {
                message: format!("cannot stat firmware '{}': {e}", path.display()),
                source: Some(e),
            }
        }
    })?;

    if !meta.is_file() {
        return Err(HwError::invalid_input_with_hint(
            format!("firmware path '{}' is not a regular file", path.display()),
            "Pass a regular firmware file (.bin, .hex, .elf, or .uf2) to --firmware.",
        ));
    }

    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }

    Ok((total, hex::encode(hasher.finalize())))
}

/// Build a [`FlashPlan`] and associated [`SafetyCheck`] list for a [`FlashRequest`].
///
/// Always validates the firmware file (size + SHA-256), timeout, target, board/tool
/// resolution, and constructs the exact argv or UF2 destination path without
/// mutating any hardware or filesystem state.
pub fn build_flash_plan(
    req: &FlashRequest,
    known_ports: &[SerialPortInfo],
    env: &dyn FlashEnvironment,
) -> HwResult<(FlashPlan, Vec<SafetyCheck>)> {
    let timeout = validate_timeout_ms(req.timeout_ms)?;
    let (firmware_size_bytes, firmware_sha256) = compute_file_sha256(&req.firmware_path)?;

    let mut checks = vec![
        SafetyCheck::pass(
            "firmware_exists",
            format!(
                "{} ({} bytes, sha256={})",
                req.firmware_path.display(),
                firmware_size_bytes,
                &firmware_sha256[..12]
            ),
        ),
        SafetyCheck::pass(
            "timeout_bounded",
            format!("bounded to {}ms", timeout.as_millis()),
        ),
    ];

    let normalized_target = normalize_target(&req.target);
    let matched_port = known_ports.iter().find(|p| {
        p.port_name.eq_ignore_ascii_case(&normalized_target)
            || p.id.eq_ignore_ascii_case(req.target.trim())
    });

    let fw_ext = req
        .firmware_path
        .extension()
        .and_then(OsStr::to_str)
        .map(|s| s.to_ascii_lowercase());

    let explicit_uf2_dir = parse_uf2_target_path(&req.target)
        .filter(|p| p.is_dir())
        .and_then(|p| inspect_uf2_dir(&p));

    let resolved_board = resolve_board_family(
        req.board,
        req.tool,
        fw_ext.as_deref(),
        matched_port,
        req.fqbn.as_deref(),
        explicit_uf2_dir.is_some(),
    );
    let resolved_tool = resolve_flash_tool(
        req.tool,
        resolved_board,
        fw_ext.as_deref(),
        matched_port,
        req.fqbn.as_deref(),
        explicit_uf2_dir.is_some(),
    )?;

    let mut notes = Vec::new();

    if resolved_tool == FlashToolKind::Uf2 {
        let drive = resolve_uf2_drive(&req.target, env)?;
        let file_name = safe_firmware_filename(&req.firmware_path)?;
        let destination = drive.root.join(&file_name);

        if let Some(ref model) = drive.model {
            notes.push(format!("UF2 drive model: {model}"));
        }
        if let Some(ref board_id) = drive.board_id {
            notes.push(format!("UF2 board ID: {board_id}"));
        }
        if fw_ext.as_deref() != Some("uf2") {
            notes.push(
                "Warning: firmware file does not have a .uf2 extension; verify target bootloader compatibility.".to_string(),
            );
        }

        checks.push(SafetyCheck::pass(
            "uf2_bootloader_verified",
            format!("INFO_UF2.TXT present at {}", drive.info_file.display()),
        ));

        let plan = FlashPlan {
            target: drive.root.to_string_lossy().to_string(),
            firmware_path: req.firmware_path.clone(),
            firmware_size_bytes,
            firmware_sha256,
            board: resolved_board,
            tool: FlashToolKind::Uf2,
            command_argv: Vec::new(),
            uf2_destination: Some(destination),
            notes,
        };
        return Ok((plan, checks));
    }

    let resolved_binary = env.resolve_tool_binary(resolved_tool);
    let binary_for_argv = match resolved_binary {
        Some(ref bin) => {
            checks.push(SafetyCheck::pass(
                "flash_tool_available",
                format!("{} found at {bin}", resolved_tool.as_str()),
            ));
            bin.clone()
        }
        None => {
            checks.push(SafetyCheck::fail(
                "flash_tool_available",
                format!(
                    "flash tool '{}' was not found on PATH; install it before running with --apply",
                    resolved_tool.as_str()
                ),
            ));
            notes.push(format!(
                "Tool '{}' is not currently installed on PATH; dry-run preview shows the command that would be executed.",
                resolved_tool.as_str()
            ));
            default_binary_name(resolved_tool).to_string()
        }
    };

    let command_argv = build_external_argv(
        resolved_tool,
        &binary_for_argv,
        &normalized_target,
        req,
        resolved_board,
        fw_ext.as_deref(),
        &mut notes,
    )?;

    let plan = FlashPlan {
        target: normalized_target,
        firmware_path: req.firmware_path.clone(),
        firmware_size_bytes,
        firmware_sha256,
        board: resolved_board,
        tool: resolved_tool,
        command_argv,
        uf2_destination: None,
        notes,
    };

    Ok((plan, checks))
}

/// Execute a previously built [`FlashPlan`] (`--apply` mode only).
pub fn execute_flash_plan(
    plan: &FlashPlan,
    timeout: Duration,
    env: &dyn FlashEnvironment,
) -> HwResult<FlashResult> {
    if plan.tool == FlashToolKind::Uf2 {
        let dest_path = plan.uf2_destination.as_ref().ok_or_else(|| {
            HwError::invalid_input("UF2 flash plan is missing uf2_destination path")
        })?;
        let dest_dir = dest_path.parent().ok_or_else(|| {
            HwError::invalid_input("UF2 destination path has no parent directory")
        })?;

        let started = Instant::now();
        let written_path = flash_uf2_to_dir(
            &plan.firmware_path,
            dest_dir,
            plan.firmware_size_bytes,
        )?;
        let elapsed_ms = started.elapsed().as_millis() as u64;

        return Ok(FlashResult {
            dry_run: false,
            plan: plan.clone(),
            executed: true,
            exit_code: Some(0),
            stdout: Some(format!(
                "Copied {} ({} bytes) to {}",
                plan.firmware_path.display(),
                plan.firmware_size_bytes,
                written_path.display()
            )),
            stderr: None,
            elapsed_ms: Some(elapsed_ms),
            preview: None,
        });
    }

    if env.resolve_tool_binary(plan.tool).is_none() {
        return Err(HwError::not_found_with_hint(
            format!("external flash tool '{}' is not installed on PATH", plan.tool.as_str()),
            format!(
                "Install '{}' and ensure it is available on PATH, then re-run `hwctl doctor`.",
                plan.tool.as_str()
            ),
        ));
    }

    if plan.command_argv.is_empty() {
        return Err(HwError::invalid_input("flash plan has empty command_argv"));
    }

    let output = env.run_command(&plan.command_argv, timeout)?;
    if output.exit_code != 0 {
        let detail = if !output.stderr.trim().is_empty() {
            output.stderr.trim()
        } else if !output.stdout.trim().is_empty() {
            output.stdout.trim()
        } else {
            "no diagnostic output"
        };
        return Err(HwError::backend_with_hint(
            "serial",
            format!(
                "flash tool '{}' failed with exit code {}: {}",
                plan.tool.as_str(),
                output.exit_code,
                truncate_diagnostic(detail, 400)
            ),
            "Verify the board is in bootloader mode, the port is not busy, and the baud/chip flags match.",
        ));
    }

    Ok(FlashResult {
        dry_run: false,
        plan: plan.clone(),
        executed: true,
        exit_code: Some(output.exit_code),
        stdout: (!output.stdout.is_empty()).then_some(output.stdout),
        stderr: (!output.stderr.is_empty()).then_some(output.stderr),
        elapsed_ms: Some(output.elapsed_ms),
        preview: None,
    })
}

/// Atomically copy a UF2 firmware file into a verified UF2 bootloader directory.
///
/// Re-checks that `INFO_UF2.TXT` is present in `dest_dir`, streams the firmware
/// into a same-directory temporary file with `sync_all()`, and atomically
/// renames it into place. If a virtual FAT UF2 bootloader rejects `rename`,
/// cleans up the temp file and falls back to a direct copy.
pub fn flash_uf2_to_dir(
    firmware_path: &Path,
    dest_dir: &Path,
    expected_size: u64,
) -> HwResult<PathBuf> {
    if inspect_uf2_dir(dest_dir).is_none() {
        return Err(HwError::device_blocked(
            dest_dir.display().to_string(),
            "destination directory does not contain INFO_UF2.TXT",
            Some("UF2 flashing only writes to directories verified to contain INFO_UF2.TXT.".to_string()),
        ));
    }

    let file_name = safe_firmware_filename(firmware_path)?;
    let dest_path = dest_dir.join(&file_name);

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".hwctl-uf2-{}-{}.tmp", std::process::id(), nonce);
    let tmp_path = dest_dir.join(tmp_name);

    let copy_result: io::Result<u64> = (|| {
        let mut src = File::open(firmware_path)?;
        let mut dst = File::create(&tmp_path)?;
        let written = io::copy(&mut src, &mut dst)?;
        dst.flush()?;
        dst.sync_all()?;
        Ok(written)
    })();

    let written = match copy_result {
        Ok(n) => n,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(HwError::Io {
                message: format!("failed staging UF2 image at '{}': {err}", tmp_path.display()),
                source: Some(err),
            });
        }
    };

    if written != expected_size {
        let _ = fs::remove_file(&tmp_path);
        return Err(HwError::io(format!(
            "short write staging UF2 image: wrote {written} bytes, expected {expected_size}"
        )));
    }

    if let Err(rename_err) = fs::rename(&tmp_path, &dest_path) {
        let _ = fs::remove_file(&tmp_path);
        // Some virtual FAT UF2 bootloaders reject renaming a .tmp file to .uf2;
        // fall back to direct copy into the verified UF2 volume.
        let direct_written = fs::copy(firmware_path, &dest_path).map_err(|copy_err| {
            HwError::Io {
                message: format!(
                    "failed moving UF2 image to '{}' (rename: {rename_err}; direct copy: {copy_err})",
                    dest_path.display()
                ),
                source: Some(copy_err),
            }
        })?;
        if direct_written != expected_size {
            return Err(HwError::io(format!(
                "short write copying UF2 image: wrote {direct_written} bytes, expected {expected_size}"
            )));
        }
    }

    Ok(dest_path)
}

fn resolve_board_family(
    requested_board: BoardFamily,
    requested_tool: FlashToolKind,
    fw_ext: Option<&str>,
    matched_port: Option<&SerialPortInfo>,
    fqbn: Option<&str>,
    target_is_uf2_dir: bool,
) -> BoardFamily {
    if requested_board != BoardFamily::Auto {
        return requested_board;
    }

    if target_is_uf2_dir || requested_tool == FlashToolKind::Uf2 || fw_ext == Some("uf2") {
        if let Some(port) = matched_port {
            if let Some(hint) = port.board_hint.as_deref() {
                if let Ok(family) = hint.parse::<BoardFamily>() {
                    return family;
                }
            }
        }
        return BoardFamily::Uf2;
    }

    if fqbn.is_some() || matches!(requested_tool, FlashToolKind::ArduinoCli | FlashToolKind::Avrdude)
    {
        return BoardFamily::Arduino;
    }

    match requested_tool {
        FlashToolKind::Esptool => return BoardFamily::Esp32,
        FlashToolKind::Picotool => return BoardFamily::Rp2040,
        FlashToolKind::Stm32flash => return BoardFamily::Stm32,
        _ => {}
    }

    if let Some(port) = matched_port {
        if let Some(hint) = port.board_hint.as_deref() {
            if let Ok(family) = hint.parse::<BoardFamily>() {
                return family;
            }
        }
    }

    BoardFamily::Auto
}

fn resolve_flash_tool(
    requested_tool: FlashToolKind,
    resolved_board: BoardFamily,
    fw_ext: Option<&str>,
    matched_port: Option<&SerialPortInfo>,
    fqbn: Option<&str>,
    target_is_uf2_dir: bool,
) -> HwResult<FlashToolKind> {
    if requested_tool != FlashToolKind::Auto {
        return Ok(requested_tool);
    }

    if target_is_uf2_dir || fw_ext == Some("uf2") || resolved_board == BoardFamily::Uf2 {
        return Ok(FlashToolKind::Uf2);
    }

    if fqbn.is_some() {
        return Ok(FlashToolKind::ArduinoCli);
    }

    if let Some(port) = matched_port {
        if let Some(tool_name) = port.default_flash_tool.as_deref() {
            if let Ok(tool) = tool_name.parse::<FlashToolKind>() {
                if tool != FlashToolKind::Auto {
                    return Ok(tool);
                }
            }
        }
    }

    match resolved_board {
        BoardFamily::Esp32 => Ok(FlashToolKind::Esptool),
        BoardFamily::Arduino => Ok(FlashToolKind::Avrdude),
        BoardFamily::Rp2040 => Ok(FlashToolKind::Picotool),
        BoardFamily::Stm32 => Ok(FlashToolKind::Stm32flash),
        BoardFamily::Uf2 => Ok(FlashToolKind::Uf2),
        BoardFamily::Auto => Err(HwError::invalid_input_with_hint(
            "could not infer flash tool automatically from target or firmware",
            "Pass --board (esp32, arduino, rp2040, stm32, uf2) or --tool (esptool, avrdude, probe-rs, arduino-cli, dfu-util, stm32flash, bossac, picotool, uf2).",
        )),
    }
}

fn resolve_uf2_drive(target: &str, env: &dyn FlashEnvironment) -> HwResult<Uf2DriveInfo> {
    let trimmed = target.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("auto")
        || trimmed.eq_ignore_ascii_case("uf2")
    {
        let drives = env.detect_uf2_drives();
        return match drives.len() {
            0 => Err(HwError::not_found_with_hint(
                "no UF2 bootloader drive containing INFO_UF2.TXT was found",
                "Put the board into BOOTSEL/UF2 bootloader mode or pass the mount directory path explicitly.",
            )),
            1 => Ok(drives.into_iter().next().expect("checked len == 1")),
            _ => Err(HwError::ambiguous(
                target,
                drives
                    .into_iter()
                    .map(|d| d.root.to_string_lossy().to_string())
                    .collect(),
            )),
        };
    }

    let path = parse_uf2_target_path(trimmed).ok_or_else(|| {
        HwError::invalid_input(format!("invalid UF2 target path '{target}'"))
    })?;

    if !path.exists() {
        return Err(HwError::not_found_with_hint(
            format!("UF2 target directory '{}' does not exist", path.display()),
            "Pass a mounted UF2 volume path containing INFO_UF2.TXT or use 'auto'.",
        ));
    }

    if !path.is_dir() {
        return Err(HwError::invalid_input_with_hint(
            format!("UF2 target '{}' is not a directory", path.display()),
            "Pass the UF2 mount directory containing INFO_UF2.TXT.",
        ));
    }

    inspect_uf2_dir(&path).ok_or_else(|| {
        HwError::device_blocked(
            path.display().to_string(),
            "target directory does not contain INFO_UF2.TXT",
            Some("Refusing to copy UF2 firmware into a non-UF2 directory. Verify the mount path contains INFO_UF2.TXT.".to_string()),
        )
    })
}

/// Windows batch/shell metacharacters rejected in external flasher argv operands
/// because `.CMD`/`.BAT` shims on `PATHEXT` invoke `cmd.exe`.
const UNSAFE_BATCH_CHARS: &[char] = &['&', '|', '<', '>', '%', '!', '^', '"'];

fn reject_control_or_batch_chars(label: &str, value: &str) -> HwResult<()> {
    if let Some(bad) = value
        .chars()
        .find(|c| c.is_control() || UNSAFE_BATCH_CHARS.contains(c))
    {
        return Err(HwError::invalid_input_with_hint(
            format!("{label} contains disallowed character {:?}", bad),
            "Remove control characters and shell/batch metacharacters (& | < > % ! ^ \").",
        ));
    }
    Ok(())
}

fn validate_external_operand(label: &str, value: &str) -> HwResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(HwError::invalid_input(format!("{label} cannot be empty")));
    }
    if trimmed.starts_with('-') {
        return Err(HwError::invalid_input_with_hint(
            format!("{label} ('{trimmed}') cannot start with '-'"),
            "Leading '-' is rejected to prevent flag injection into external flash tools.",
        ));
    }
    reject_control_or_batch_chars(label, trimmed)?;
    Ok(trimmed.to_string())
}

fn validate_and_normalize_firmware_arg(path: &Path, tool: FlashToolKind) -> HwResult<String> {
    let raw = path.to_string_lossy().to_string();
    if raw.trim().is_empty() {
        return Err(HwError::invalid_input("firmware path cannot be empty"));
    }
    reject_control_or_batch_chars("firmware path", &raw)?;

    if tool == FlashToolKind::Avrdude {
        // avrdude `-U flash:w:<path>:<fmt>` uses `:` as a field delimiter.
        // Only allow a Windows drive letter prefix like `C:\` or `C:/`.
        let bytes = raw.as_bytes();
        let has_drive_prefix = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        let rest = if has_drive_prefix { &raw[2..] } else { &raw };
        if rest.contains(':') {
            return Err(HwError::invalid_input_with_hint(
                format!("avrdude firmware path '{raw}' cannot contain ':' outside a Windows drive prefix"),
                "Rename or copy the firmware file to a path without ':' characters.",
            ));
        }
    }

    if path.is_relative() && raw.starts_with('-') {
        Ok(format!("./{raw}"))
    } else {
        Ok(raw)
    }
}

fn build_external_argv(
    tool: FlashToolKind,
    binary: &str,
    target: &str,
    req: &FlashRequest,
    board: BoardFamily,
    fw_ext: Option<&str>,
    notes: &mut Vec<String>,
) -> HwResult<Vec<String>> {
    if req.baud_rate == Some(0) {
        return Err(HwError::invalid_input_with_hint(
            "flash baud_rate must be greater than 0",
            "Omit --baud to use the tool default or specify a positive baud rate (e.g. 115200).",
        ));
    }

    let firmware = validate_and_normalize_firmware_arg(&req.firmware_path, tool)?;
    let require_port = |tool_name: &str| -> HwResult<String> {
        if target.is_empty() || target.eq_ignore_ascii_case("auto") {
            return Err(HwError::invalid_input_with_hint(
                format!("{tool_name} requires an explicit serial port target"),
                "Pass a serial port such as COM3 or /dev/ttyUSB0.",
            ));
        }
        validate_external_operand("target", target)
    };

    let argv = match tool {
        FlashToolKind::Esptool => {
            let port = require_port("esptool")?;
            let chip = validate_external_operand("chip", req.chip.as_deref().unwrap_or("auto"))?;
            let baud = req.baud_rate.unwrap_or(460_800).to_string();
            vec![
                binary.to_string(),
                "--chip".to_string(),
                chip,
                "--port".to_string(),
                port,
                "--baud".to_string(),
                baud,
                "write_flash".to_string(),
                "-z".to_string(),
                "0x0".to_string(),
                firmware,
            ]
        }
        FlashToolKind::Avrdude => {
            let port = require_port("avrdude")?;
            let chip =
                validate_external_operand("chip", req.chip.as_deref().unwrap_or("atmega328p"))?;
            let baud = req.baud_rate.unwrap_or(115_200).to_string();
            let format_flag = match fw_ext {
                Some("bin") => "r",
                _ => "i",
            };
            vec![
                binary.to_string(),
                "-p".to_string(),
                chip,
                "-c".to_string(),
                "arduino".to_string(),
                "-P".to_string(),
                port,
                "-b".to_string(),
                baud,
                "-D".to_string(),
                "-U".to_string(),
                format!("flash:w:{firmware}:{format_flag}"),
            ]
        }
        FlashToolKind::ProbeRs => {
            let chip_raw = req.chip.as_deref().ok_or_else(|| {
                HwError::invalid_input_with_hint(
                    "probe-rs requires --chip (e.g. STM32F401RETx or RP2040)",
                    "Pass --chip <TARGET_CHIP> when flashing with probe-rs.",
                )
            })?;
            let chip = validate_external_operand("chip", chip_raw)?;
            let mut args = vec![
                binary.to_string(),
                "download".to_string(),
                "--chip".to_string(),
                chip,
            ];
            if !target.is_empty()
                && !target.eq_ignore_ascii_case("auto")
                && !looks_like_serial_port(target)
            {
                let probe = validate_external_operand("target", target)?;
                args.push("--probe".to_string());
                args.push(probe);
            }
            args.push(firmware);
            args
        }
        FlashToolKind::ArduinoCli => {
            let port = require_port("arduino-cli")?;
            let fqbn_raw = req.fqbn.as_deref().ok_or_else(|| {
                HwError::invalid_input_with_hint(
                    "arduino-cli requires --fqbn (e.g. arduino:avr:uno)",
                    "Pass --fqbn <BOARD_FQBN> when flashing with arduino-cli.",
                )
            })?;
            let fqbn = validate_external_operand("fqbn", fqbn_raw)?;
            vec![
                binary.to_string(),
                "upload".to_string(),
                "-p".to_string(),
                port,
                "--fqbn".to_string(),
                fqbn,
                "--input-file".to_string(),
                firmware,
            ]
        }
        FlashToolKind::DfuUtil => {
            let mut args = vec![
                binary.to_string(),
                "-a".to_string(),
                "0".to_string(),
            ];
            if board == BoardFamily::Stm32 && fw_ext == Some("bin") {
                args.push("-s".to_string());
                args.push("0x08000000:leave".to_string());
                notes.push("Using default STM32 flash base address 0x08000000:leave.".to_string());
            }
            args.push("-D".to_string());
            args.push(firmware);
            args
        }
        FlashToolKind::Stm32flash => {
            let port = require_port("stm32flash")?;
            let baud = req.baud_rate.unwrap_or(115_200).to_string();
            vec![
                binary.to_string(),
                "-w".to_string(),
                firmware,
                "-v".to_string(),
                "-g".to_string(),
                "0x0".to_string(),
                "-b".to_string(),
                baud,
                port,
            ]
        }
        FlashToolKind::Bossac => {
            let port = require_port("bossac")?;
            vec![
                binary.to_string(),
                "-i".to_string(),
                "-d".to_string(),
                format!("--port={port}"),
                "-U".to_string(),
                "true".to_string(),
                "-e".to_string(),
                "-w".to_string(),
                "-v".to_string(),
                firmware,
                "-R".to_string(),
            ]
        }
        FlashToolKind::Picotool => {
            vec![
                binary.to_string(),
                "load".to_string(),
                "-f".to_string(),
                "-x".to_string(),
                firmware,
            ]
        }
        FlashToolKind::Auto | FlashToolKind::Uf2 => {
            unreachable!("Auto and Uf2 are handled before build_external_argv")
        }
    };

    Ok(argv)
}

fn default_binary_name(tool: FlashToolKind) -> &'static str {
    match tool {
        FlashToolKind::Esptool => "esptool",
        FlashToolKind::Avrdude => "avrdude",
        FlashToolKind::ProbeRs => "probe-rs",
        FlashToolKind::ArduinoCli => "arduino-cli",
        FlashToolKind::DfuUtil => "dfu-util",
        FlashToolKind::Stm32flash => "stm32flash",
        FlashToolKind::Bossac => "bossac",
        FlashToolKind::Picotool => "picotool",
        FlashToolKind::Uf2 => "uf2",
        FlashToolKind::Auto => "auto",
    }
}

fn normalize_target(raw: &str) -> String {
    normalize_port_name(raw)
}

fn parse_uf2_target_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case("uf2:") {
        trimmed[4..].trim()
    } else if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let rest = &trimmed[7..];
        // Handle Windows file:///C:/... URIs cleanly.
        #[cfg(windows)]
        {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' {
                &rest[1..]
            } else {
                rest
            }
        }
        #[cfg(not(windows))]
        {
            rest
        }
    } else {
        trimmed
    };

    if stripped.is_empty() {
        None
    } else {
        Some(PathBuf::from(stripped))
    }
}

fn safe_firmware_filename(firmware_path: &Path) -> HwResult<String> {
    let name = firmware_path.file_name().ok_or_else(|| {
        HwError::invalid_input(format!(
            "firmware path '{}' has no valid filename",
            firmware_path.display()
        ))
    })?;
    let name_str = name.to_string_lossy().to_string();
    let mut comps = Path::new(&name_str).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) if !name_str.is_empty() => Ok(name_str),
        _ => Err(HwError::invalid_input(format!(
            "unsafe firmware filename '{name_str}'"
        ))),
    }
}

fn looks_like_serial_port(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    (lower.starts_with("com") && lower[3..].bytes().all(|b| b.is_ascii_digit()) && lower.len() > 3)
        || lower.starts_with("/dev/tty")
        || lower.starts_with("/dev/cu.")
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn truncate_diagnostic(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

/// Find an executable on `PATH` (handling Windows `PATHEXT` suffixes).
fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let candidate_path = Path::new(name);
    if candidate_path.is_absolute() && candidate_path.is_file() {
        return Some(candidate_path.to_path_buf());
    }

    #[cfg(windows)]
    let exts: Vec<String> = {
        let has_ext = Path::new(name).extension().is_some();
        if has_ext {
            vec![String::new()]
        } else {
            let pathext = std::env::var("PATHEXT")
                .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string());
            let mut list: Vec<String> = pathext
                .split(';')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            list.push(String::new());
            list
        }
    };

    #[cfg(not(windows))]
    let exts: Vec<String> = vec![String::new()];

    for dir in std::env::split_paths(&path_var) {
        for ext in &exts {
            let full = dir.join(format!("{name}{ext}"));
            if full.is_file() {
                return Some(full);
            }
        }
    }

    None
}

fn probe_tool_version(binary: &Path, args: &[&str]) -> Option<String> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(binary.to_string_lossy().to_string());
    argv.extend(args.iter().map(|s| (*s).to_string()));

    let output = run_process_bounded(&argv, VERSION_PROBE_TIMEOUT).ok()?;
    let combined = if !output.stdout.trim().is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    combined
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate_diagnostic(line, 120))
}

/// Spawn a subprocess directly (no shell) with concurrent pipe readers and a hard timeout.
pub fn run_process_bounded(argv: &[String], timeout: Duration) -> HwResult<CommandOutput> {
    let Some((program, args)) = argv.split_first() else {
        return Err(HwError::invalid_input("command argv cannot be empty"));
    };

    let started = Instant::now();
    let deadline = started + timeout;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                HwError::not_found(format!("executable '{program}' not found"))
            } else {
                HwError::Io {
                    message: format!("failed to spawn '{program}': {e}"),
                    source: Some(e),
                }
            }
        })?;

    let stdout_handle = child.stdout.take().map(spawn_bounded_reader);
    let stderr_handle = child.stderr.take().map(spawn_bounded_reader);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Detach pipe reader threads on timeout instead of blocking on `join()`:
                    // a grandchild process spawned by a flasher or `.cmd`/`.bat` shim may keep
                    // stdout/stderr open after the immediate child is killed.
                    drop(stdout_handle);
                    drop(stderr_handle);
                    return Err(HwError::timeout(
                        format!("command '{program}'"),
                        timeout.as_millis() as u64,
                    ));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(remaining.min(CHILD_POLL_INTERVAL));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(HwError::Io {
                    message: format!("failed waiting on '{program}': {err}"),
                    source: Some(err),
                });
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok(CommandOutput {
        exit_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout_bytes).to_string(),
        stderr: String::from_utf8_lossy(&stderr_bytes).to_string(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn spawn_bounded_reader<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut out = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if out.len() < MAX_CAPTURE_BYTES {
                        let keep = n.min(MAX_CAPTURE_BYTES - out.len());
                        out.extend_from_slice(&chunk[..keep]);
                    }
                    // Continue draining pipe even after capture cap so child never blocks on write.
                }
                Err(_) => break,
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_arg_validation_handles_leading_dash_and_avrdude_colons() {
        // Leading '-' on relative path is normalized with './'
        assert_eq!(
            validate_and_normalize_firmware_arg(Path::new("-fw.bin"), FlashToolKind::Esptool)
                .unwrap(),
            "./-fw.bin"
        );
        // Windows drive letter colon is allowed for avrdude
        assert_eq!(
            validate_and_normalize_firmware_arg(
                Path::new(r"C:\builds\blink.hex"),
                FlashToolKind::Avrdude
            )
            .unwrap(),
            r"C:\builds\blink.hex"
        );
        // Non-drive colon is rejected for avrdude
        assert!(matches!(
            validate_and_normalize_firmware_arg(
                Path::new(r"C:\builds\a:b.hex"),
                FlashToolKind::Avrdude
            ),
            Err(HwError::InvalidInput { .. })
        ));
        // Batch metacharacters rejected in firmware paths
        assert!(matches!(
            validate_and_normalize_firmware_arg(
                Path::new("fw&evil.bin"),
                FlashToolKind::Esptool
            ),
            Err(HwError::InvalidInput { .. })
        ));
    }
}
