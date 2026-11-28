//! Application orchestration connecting CLI / MCP to all hardware backends.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hwctl_ble::{BleBackend, BtleplugBackend};
use hwctl_core::config::{default_config_path, HwConfig};
use hwctl_core::device::{expand_alias, resolve_device_for_kind, DeviceKind, DeviceSummary};
use hwctl_core::envelope::{HwError, HwResult};
use hwctl_core::safety::{decode_hex_bytes, ApplyMode};
use hwctl_core::traits::{
    BleAdapterInfo, BleDeviceDetail, BleDeviceInfo, BleReadRequest, BleReadResult, BleScanRequest,
    BleSubscribeRequest, BleSubscribeResult, BleWriteRequest, BleWriteResult, CancelJobRequest,
    CancelJobResult, FlashRequest, FlashResult, FlashToolStatus, LabelRequest, PrintJobInfo,
    PrintRequest, PrintResult, PrinterBackend, PrinterInfo, PrinterStatus, SerialBackend,
    SerialPortInfo, SerialQueryRequest, SerialQueryResult, SerialReadRequest, SerialReadResult,
    SerialResetRequest, SerialResetResult, SerialWriteRequest, SerialWriteResult, UsbBackend,
    UsbBusNode, UsbControlRequest, UsbControlResult, UsbDeviceDetail, UsbDeviceInfo,
    UsbReadRequest, UsbReadResult, UsbWriteRequest, UsbWriteResult,
};
use hwctl_printer::SystemPrinterBackend;
use hwctl_serial::{detect_uf2_drives, SerialPortBackend};
use serde::{Deserialize, Serialize};

use crate::cli::{
    resolve_text_file_hex, resolve_utf8_hex_base64, resolve_utf8_hex_file, AliasCommands,
    BleCommands, Commands, PrinterCommands, SerialCommands, SerialFlashArgs, UsbCommands,
};

/// Subsystem status block included in `hwctl doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubsystemHealth {
    pub ok: bool,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summary of a detected UF2 bootloader drive for `hwctl doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorUf2Drive {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board_id: Option<String>,
}

/// Structured output for `hwctl doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub config_path: String,
    pub aliases_count: usize,
    pub serial: SubsystemHealth,
    pub usb: SubsystemHealth,
    pub ble: SubsystemHealth,
    pub printer: SubsystemHealth,
    pub flash_tools: Vec<FlashToolStatus>,
    pub uf2_drives: Vec<DoctorUf2Drive>,
}

/// Structured output for `hwctl alias list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AliasListOutput {
    pub config_path: String,
    pub aliases: BTreeMap<String, String>,
}

/// Structured output for `hwctl alias set` / `remove`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AliasMutationOutput {
    pub config_path: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub removed: bool,
}

/// Typed command output rendered either as human tables or JSON `Envelope<T>`.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum CommandOutput {
    Devices(Vec<DeviceSummary>),
    Doctor(DoctorReport),
    AliasList(AliasListOutput),
    AliasMutation(AliasMutationOutput),
    SerialPorts(Vec<SerialPortInfo>),
    SerialPort(SerialPortInfo),
    SerialRead(SerialReadResult),
    SerialWrite(SerialWriteResult),
    SerialQuery(SerialQueryResult),
    SerialReset(SerialResetResult),
    SerialFlash(FlashResult),
    UsbDevices(Vec<UsbDeviceInfo>),
    UsbDetail(UsbDeviceDetail),
    UsbTree(Vec<UsbBusNode>),
    UsbRead(UsbReadResult),
    UsbWrite(UsbWriteResult),
    UsbControl(UsbControlResult),
    BleAdapters(Vec<BleAdapterInfo>),
    BleDevices(Vec<BleDeviceInfo>),
    BleDetail(BleDeviceDetail),
    BleRead(BleReadResult),
    BleSubscribe(BleSubscribeResult),
    BleWrite(BleWriteResult),
    Printers(Vec<PrinterInfo>),
    PrinterStatus(PrinterStatus),
    PrintJobs(Vec<PrintJobInfo>),
    Print(PrintResult),
    CancelJob(CancelJobResult),
}

/// Execution outcome carrying command name, dry-run flag, warnings, and payload.
#[derive(Debug, Clone)]
pub struct ExecutionOutcome {
    pub command: &'static str,
    pub dry_run: bool,
    pub warnings: Vec<String>,
    pub output: CommandOutput,
}

impl ExecutionOutcome {
    pub fn ok(command: &'static str, output: CommandOutput) -> Self {
        Self {
            command,
            dry_run: false,
            warnings: Vec::new(),
            output,
        }
    }

    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings = warnings;
        self
    }
}

/// Shared application context constructed once per CLI invocation or MCP server session.
pub struct AppContext {
    pub config_path: PathBuf,
    pub config: HwConfig,
    pub serial: SerialPortBackend,
    pub usb: hwctl_usb::NusbBackend,
    pub ble: BtleplugBackend,
    pub printer: SystemPrinterBackend,
}

impl AppContext {
    /// Load configuration from `config_override` (or default path) and construct all backends.
    pub fn load(config_override: Option<PathBuf>) -> HwResult<Self> {
        let config_path = match config_override {
            Some(p) => p,
            None => default_config_path()?,
        };
        let config = HwConfig::load_from(&config_path)?;
        let aliases = config.aliases.clone();

        Ok(Self {
            config_path,
            config,
            serial: SerialPortBackend::new(),
            usb: hwctl_usb::NusbBackend::new().with_aliases(aliases.clone()),
            ble: BtleplugBackend::with_aliases(aliases),
            printer: SystemPrinterBackend::new(),
        })
    }

    /// Expand a user-configured alias for serial targets, and resolve against
    /// enumerated serial ports when possible.
    pub fn resolve_serial_target(&self, raw: &str, allow_path_or_unlisted: bool) -> HwResult<String> {
        let expanded = expand_alias(raw, &self.config.aliases)?;
        if allow_path_or_unlisted
            && (expanded.eq_ignore_ascii_case("auto")
                || expanded.eq_ignore_ascii_case("uf2")
                || Path::new(&expanded).is_dir())
        {
            return Ok(expanded);
        }

        if let Ok(ports) = self.serial.list_ports() {
            if !ports.is_empty() {
                let summaries: Vec<DeviceSummary> =
                    ports.iter().map(SerialPortInfo::to_device_summary).collect();
                let empty_aliases = BTreeMap::new();
                match resolve_device_for_kind(&expanded, DeviceKind::Serial, &summaries, &empty_aliases) {
                    Ok(matched) => {
                        return Ok(matched.address.clone().unwrap_or_else(|| matched.name.clone()));
                    }
                    Err(err @ HwError::AmbiguousDevice { .. })
                    | Err(err @ HwError::InvalidInput { .. }) => {
                        return Err(err);
                    }
                    Err(HwError::NotFound { .. }) if allow_path_or_unlisted => {}
                    Err(err) => return Err(err),
                }
            }
        }

        // Strip canonical `serial:` prefix if present when passing through to backend.
        let stripped = expanded
            .strip_prefix("serial:")
            .or_else(|| expanded.strip_prefix("SERIAL:"))
            .unwrap_or(&expanded);
        Ok(stripped.to_string())
    }

    /// Expand a user-configured alias for printer targets (supports OS queue names,
    /// `printer:...`, `tcp://...`, and `file://...`).
    pub fn expand_printer_target(&self, raw: &str) -> HwResult<String> {
        expand_alias(raw, &self.config.aliases)
    }

    /// Unified `hwctl list` across serial, USB, BLE adapters, and printers.
    pub async fn list_devices(&self, kind_filter: Option<DeviceKind>) -> HwResult<ExecutionOutcome> {
        let mut devices = Vec::new();
        let mut warnings = Vec::new();

        let include = |k: DeviceKind| kind_filter.is_none_or(|f| f == k);

        if include(DeviceKind::Serial) {
            match self.serial.list_ports() {
                Ok(ports) => devices.extend(ports.iter().map(SerialPortInfo::to_device_summary)),
                Err(e) => warnings.push(format!("serial enumeration failed: {e}")),
            }
        }

        if include(DeviceKind::Usb) {
            match self.usb.list_devices() {
                Ok(usb_devs) => devices.extend(usb_devs.iter().map(UsbDeviceInfo::to_device_summary)),
                Err(e) => warnings.push(format!("usb enumeration failed: {e}")),
            }
        }

        if include(DeviceKind::Ble) {
            match self.ble.list_adapters().await {
                Ok(adapters) => {
                    for adapter in adapters {
                        let mut metadata = BTreeMap::new();
                        metadata.insert("role".to_string(), "adapter".to_string());
                        if let Some(powered) = adapter.powered {
                            metadata.insert("powered".to_string(), powered.to_string());
                        }
                        let adapter_suffix = adapter
                            .id
                            .strip_prefix("ble-adapter:")
                            .unwrap_or(&adapter.id);
                        devices.push(DeviceSummary {
                            id: DeviceSummary::canonical_id(
                                DeviceKind::Ble,
                                &format!("adapter:{adapter_suffix}"),
                            ),
                            kind: DeviceKind::Ble,
                            name: adapter.name,
                            vendor_id: None,
                            product_id: None,
                            serial_number: None,
                            manufacturer: None,
                            address: Some(adapter.id),
                            board_hint: None,
                            metadata,
                        });
                    }
                }
                Err(e) => warnings.push(format!("ble adapter check failed: {e}")),
            }
        }

        if include(DeviceKind::Printer) {
            match self.printer.list_printers() {
                Ok(printers) => devices.extend(printers.iter().map(PrinterInfo::to_device_summary)),
                Err(e) => warnings.push(format!("printer enumeration failed: {e}")),
            }
        }

        Ok(ExecutionOutcome::ok("list", CommandOutput::Devices(devices)).with_warnings(warnings))
    }

    /// Unified `hwctl doctor` health & environment check.
    pub async fn doctor(&self) -> HwResult<ExecutionOutcome> {
        let mut warnings = Vec::new();

        let serial = match self.serial.list_ports() {
            Ok(ports) => SubsystemHealth {
                ok: true,
                count: ports.len(),
                detail: if ports.is_empty() {
                    Some("no active serial ports".to_string())
                } else {
                    Some(
                        ports
                            .iter()
                            .map(|p| p.port_name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                },
                error: None,
            },
            Err(e) => {
                warnings.push(format!("serial check error: {e}"));
                SubsystemHealth {
                    ok: false,
                    count: 0,
                    detail: None,
                    error: Some(e.to_string()),
                }
            }
        };

        let usb = match self.usb.list_devices() {
            Ok(devs) => SubsystemHealth {
                ok: true,
                count: devs.len(),
                detail: Some(format!("{} USB device(s) visible via nusb", devs.len())),
                error: None,
            },
            Err(e) => {
                warnings.push(format!("usb check error: {e}"));
                SubsystemHealth {
                    ok: false,
                    count: 0,
                    detail: None,
                    error: Some(e.to_string()),
                }
            }
        };

        let ble = match self.ble.list_adapters().await {
            Ok(adapters) => SubsystemHealth {
                ok: !adapters.is_empty(),
                count: adapters.len(),
                detail: if adapters.is_empty() {
                    Some("no Bluetooth LE adapters detected".to_string())
                } else {
                    Some(
                        adapters
                            .iter()
                            .map(|a| a.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                },
                error: None,
            },
            Err(e) => {
                warnings.push(format!("ble check error: {e}"));
                SubsystemHealth {
                    ok: false,
                    count: 0,
                    detail: None,
                    error: Some(e.to_string()),
                }
            }
        };

        let printer = match self.printer.list_printers() {
            Ok(printers) => {
                let default_name = printers
                    .iter()
                    .find(|p| p.is_default)
                    .map(|p| format!("default: {}", p.name));
                SubsystemHealth {
                    ok: true,
                    count: printers.len(),
                    detail: default_name.or_else(|| Some(format!("{} queue(s)", printers.len()))),
                    error: None,
                }
            }
            Err(e) => {
                warnings.push(format!("printer check error: {e}"));
                SubsystemHealth {
                    ok: false,
                    count: 0,
                    detail: None,
                    error: Some(e.to_string()),
                }
            }
        };

        let flash_tools = self.serial.detect_flash_tools();
        let uf2_drives: Vec<DoctorUf2Drive> = detect_uf2_drives()
            .into_iter()
            .map(|d| DoctorUf2Drive {
                path: d.root.display().to_string(),
                model: d.model,
                board_id: d.board_id,
            })
            .collect();

        let report = DoctorReport {
            config_path: self.config_path.display().to_string(),
            aliases_count: self.config.aliases.len(),
            serial,
            usb,
            ble,
            printer,
            flash_tools,
            uf2_drives,
        };

        Ok(ExecutionOutcome::ok("doctor", CommandOutput::Doctor(report)).with_warnings(warnings))
    }

    /// Execute a parsed CLI command (all commands except `mcp`, which runs its own stdio loop).
    pub async fn execute(&mut self, command: Commands) -> HwResult<ExecutionOutcome> {
        match command {
            Commands::List(args) => self.list_devices(args.kind).await,
            Commands::Doctor => self.doctor().await,
            Commands::Alias { action } => self.execute_alias(action),
            Commands::Serial { action } => self.execute_serial(action),
            Commands::Flash(args) => self.execute_flash(args),
            Commands::Usb { action } => self.execute_usb(action),
            Commands::Ble { action } => self.execute_ble(action).await,
            Commands::Printer { action } => self.execute_printer(action),
            Commands::Label(args) => self.execute_label(args),
            Commands::Mcp => Err(HwError::invalid_input(
                "mcp command must be handled by the stdio server entrypoint",
            )),
        }
    }

    fn execute_alias(&mut self, action: AliasCommands) -> HwResult<ExecutionOutcome> {
        match action {
            AliasCommands::List => Ok(ExecutionOutcome::ok(
                "alias.list",
                CommandOutput::AliasList(AliasListOutput {
                    config_path: self.config_path.display().to_string(),
                    aliases: self.config.aliases.clone(),
                }),
            )),
            AliasCommands::Set { name, target } => {
                self.config.set_alias(&name, &target)?;
                self.config.save_to(&self.config_path)?;
                Ok(ExecutionOutcome::ok(
                    "alias.set",
                    CommandOutput::AliasMutation(AliasMutationOutput {
                        config_path: self.config_path.display().to_string(),
                        name: name.trim().to_string(),
                        target: Some(target.trim().to_string()),
                        removed: false,
                    }),
                ))
            }
            AliasCommands::Remove { name } => {
                let removed = self.config.remove_alias(&name);
                if removed {
                    self.config.save_to(&self.config_path)?;
                }
                Ok(ExecutionOutcome::ok(
                    "alias.remove",
                    CommandOutput::AliasMutation(AliasMutationOutput {
                        config_path: self.config_path.display().to_string(),
                        name: name.trim().to_string(),
                        target: None,
                        removed,
                    }),
                ))
            }
        }
    }

    fn execute_serial(&self, action: SerialCommands) -> HwResult<ExecutionOutcome> {
        match action {
            SerialCommands::List => {
                let ports = self.serial.list_ports()?;
                Ok(ExecutionOutcome::ok(
                    "serial.list",
                    CommandOutput::SerialPorts(ports),
                ))
            }
            SerialCommands::Info { target } => {
                let resolved = self.resolve_serial_target(&target, false)?;
                let info = self.serial.port_info(&resolved)?;
                Ok(ExecutionOutcome::ok(
                    "serial.info",
                    CommandOutput::SerialPort(info),
                ))
            }
            SerialCommands::Read(args) => {
                let resolved = self.resolve_serial_target(&args.target, true)?;
                let req = SerialReadRequest {
                    port: resolved,
                    baud_rate: args.baud,
                    max_lines: args.lines,
                    max_bytes: args.bytes,
                    until_regex: args.until,
                    parse_mode: args.parse,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.serial.read(&req)?;
                Ok(ExecutionOutcome::ok(
                    "serial.read",
                    CommandOutput::SerialRead(res),
                ))
            }
            SerialCommands::Write(args) => {
                let resolved = self.resolve_serial_target(&args.target, true)?;
                let payload = resolve_utf8_hex_file(
                    args.utf8.as_deref(),
                    args.hex.as_deref(),
                    args.file.as_ref(),
                )?;
                let req = SerialWriteRequest {
                    port: resolved,
                    baud_rate: args.baud,
                    payload,
                    newline: args.newline,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.serial.write(&req, args.apply.mode())?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("serial.write", CommandOutput::SerialWrite(res))
                        .with_dry_run(dry_run),
                )
            }
            SerialCommands::Query(args) => {
                let resolved = self.resolve_serial_target(&args.target, true)?;
                let req = SerialQueryRequest {
                    port: resolved,
                    baud_rate: args.baud,
                    send: args.send.into_bytes(),
                    newline: args.newline,
                    until_regex: args.until,
                    max_lines: args.lines,
                    max_bytes: args.bytes,
                    parse_mode: args.parse,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.serial.query(&req, args.apply.mode())?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("serial.query", CommandOutput::SerialQuery(res))
                        .with_dry_run(dry_run),
                )
            }
            SerialCommands::Reset(args) => {
                let resolved = self.resolve_serial_target(&args.target, true)?;
                let req = SerialResetRequest {
                    port: resolved,
                    mode: args.mode,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.serial.reset(&req, args.apply.mode())?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("serial.reset", CommandOutput::SerialReset(res))
                        .with_dry_run(dry_run),
                )
            }
            SerialCommands::Flash(args) => self.execute_flash(args),
        }
    }

    pub fn execute_flash(&self, args: SerialFlashArgs) -> HwResult<ExecutionOutcome> {
        let resolved = self.resolve_serial_target(&args.target, true)?;
        let req = FlashRequest {
            target: resolved,
            firmware_path: args.firmware,
            board: args.board,
            tool: args.tool,
            baud_rate: args.baud,
            fqbn: args.fqbn,
            chip: args.chip,
            timeout_ms: args.timeout_ms,
        };
        let res = self.serial.flash(&req, args.apply.mode())?;
        let dry_run = res.dry_run;
        Ok(
            ExecutionOutcome::ok("serial.flash", CommandOutput::SerialFlash(res))
                .with_dry_run(dry_run),
        )
    }

    fn execute_usb(&self, action: UsbCommands) -> HwResult<ExecutionOutcome> {
        match action {
            UsbCommands::List => {
                let devices = self.usb.list_devices()?;
                Ok(ExecutionOutcome::ok(
                    "usb.list",
                    CommandOutput::UsbDevices(devices),
                ))
            }
            UsbCommands::Info { target } => {
                let detail = self.usb.device_info(&target)?;
                Ok(ExecutionOutcome::ok(
                    "usb.info",
                    CommandOutput::UsbDetail(detail),
                ))
            }
            UsbCommands::Tree => {
                let tree = self.usb.device_tree()?;
                Ok(ExecutionOutcome::ok(
                    "usb.tree",
                    CommandOutput::UsbTree(tree),
                ))
            }
            UsbCommands::Read(args) => {
                let req = UsbReadRequest {
                    target: args.target,
                    interface: args.interface,
                    endpoint: args.endpoint,
                    length: args.len,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.usb.read(&req)?;
                Ok(ExecutionOutcome::ok("usb.read", CommandOutput::UsbRead(res)))
            }
            UsbCommands::Write(args) => {
                let payload = resolve_utf8_hex_file(
                    args.utf8.as_deref(),
                    args.hex.as_deref(),
                    args.file.as_ref(),
                )?;
                let req = UsbWriteRequest {
                    target: args.target,
                    interface: args.interface,
                    endpoint: args.endpoint,
                    payload,
                    allow_system_device: args.allow_system_device,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.usb.write(&req, args.apply.mode())?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("usb.write", CommandOutput::UsbWrite(res))
                        .with_dry_run(dry_run),
                )
            }
            UsbCommands::Control(args) => {
                let data_out = match args.hex.as_deref() {
                    Some(h) => Some(decode_hex_bytes(h)?),
                    None => None,
                };
                let req = UsbControlRequest {
                    target: args.target,
                    request_type: args.request_type,
                    request: args.request,
                    value: args.value,
                    index: args.index,
                    data_out,
                    read_len: args.len,
                    allow_system_device: args.allow_system_device,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.usb.control(&req, args.apply.mode())?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("usb.control", CommandOutput::UsbControl(res))
                        .with_dry_run(dry_run),
                )
            }
        }
    }

    async fn execute_ble(&self, action: BleCommands) -> HwResult<ExecutionOutcome> {
        match action {
            BleCommands::Adapters => {
                let adapters = self.ble.list_adapters().await?;
                Ok(ExecutionOutcome::ok(
                    "ble.adapters",
                    CommandOutput::BleAdapters(adapters),
                ))
            }
            BleCommands::Scan(args) => {
                let req = BleScanRequest {
                    timeout_ms: args.timeout_ms,
                    name_filter: args.name,
                    service_filter: args.service,
                };
                let devices = self.ble.scan(&req).await?;
                Ok(ExecutionOutcome::ok(
                    "ble.scan",
                    CommandOutput::BleDevices(devices),
                ))
            }
            BleCommands::Info(args) => {
                let detail = self.ble.device_info(&args.target, args.timeout_ms).await?;
                Ok(ExecutionOutcome::ok(
                    "ble.info",
                    CommandOutput::BleDetail(detail),
                ))
            }
            BleCommands::Read(args) => {
                let req = BleReadRequest {
                    target: args.target,
                    characteristic: args.characteristic,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.ble.read_characteristic(&req).await?;
                Ok(ExecutionOutcome::ok("ble.read", CommandOutput::BleRead(res)))
            }
            BleCommands::Subscribe(args) => {
                let req = BleSubscribeRequest {
                    target: args.target,
                    characteristic: args.characteristic,
                    max_count: args.count,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.ble.subscribe(&req).await?;
                Ok(ExecutionOutcome::ok(
                    "ble.subscribe",
                    CommandOutput::BleSubscribe(res),
                ))
            }
            BleCommands::Write(args) => {
                let payload = resolve_utf8_hex_base64(
                    args.utf8.as_deref(),
                    args.hex.as_deref(),
                    args.base64.as_deref(),
                )?;
                let req = BleWriteRequest {
                    target: args.target,
                    characteristic: args.characteristic,
                    payload,
                    without_response: args.without_response,
                    timeout_ms: args.timeout_ms,
                };
                let res = self.ble.write_characteristic(&req, args.apply.mode()).await?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("ble.write", CommandOutput::BleWrite(res))
                        .with_dry_run(dry_run),
                )
            }
        }
    }

    fn execute_printer(&self, action: PrinterCommands) -> HwResult<ExecutionOutcome> {
        match action {
            PrinterCommands::List => {
                let printers = self.printer.list_printers()?;
                Ok(ExecutionOutcome::ok(
                    "printer.list",
                    CommandOutput::Printers(printers),
                ))
            }
            PrinterCommands::Status { target } => {
                let target = self.expand_printer_target(&target)?;
                let status = self.printer.status(&target)?;
                Ok(ExecutionOutcome::ok(
                    "printer.status",
                    CommandOutput::PrinterStatus(status),
                ))
            }
            PrinterCommands::Jobs { target } => {
                let target = self.expand_printer_target(&target)?;
                let jobs = self.printer.jobs(&target)?;
                Ok(ExecutionOutcome::ok(
                    "printer.jobs",
                    CommandOutput::PrintJobs(jobs),
                ))
            }
            PrinterCommands::Print(args) => {
                let target = self.expand_printer_target(&args.target)?;
                let payload = resolve_text_file_hex(
                    args.text.as_deref(),
                    args.file.as_ref(),
                    args.hex.as_deref(),
                )?;
                let req = PrintRequest {
                    target,
                    language: args.lang,
                    payload,
                    document_name: args.document_name,
                    copies: args.copies,
                };
                let res = self.printer.print(&req, args.apply.mode())?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("printer.print", CommandOutput::Print(res))
                        .with_dry_run(dry_run),
                )
            }
            PrinterCommands::Label(args) => self.execute_label(args),
            PrinterCommands::Cancel(args) => {
                let target = self.expand_printer_target(&args.target)?;
                let req = CancelJobRequest {
                    target,
                    job_id: args.job_id,
                };
                let res = self.printer.cancel_job(&req, args.apply.mode())?;
                let dry_run = res.dry_run;
                Ok(
                    ExecutionOutcome::ok("printer.cancel", CommandOutput::CancelJob(res))
                        .with_dry_run(dry_run),
                )
            }
        }
    }

    pub fn execute_label(&self, args: crate::cli::PrinterLabelArgs) -> HwResult<ExecutionOutcome> {
        let target = self.expand_printer_target(&args.target)?;
        let req = LabelRequest {
            target,
            language: args.lang,
            title: args.title,
            lines: args.text,
            barcode: args.barcode,
            qr: args.qr,
            width_mm: args.width_mm,
            height_mm: args.height_mm,
            copies: args.copies,
            cut: args.cut,
        };
        let res = self.printer.print_label(&req, args.apply.mode())?;
        let dry_run = res.dry_run;
        Ok(
            ExecutionOutcome::ok("printer.label", CommandOutput::Print(res))
                .with_dry_run(dry_run),
        )
    }

    /// Map a boolean `apply` flag (used by MCP tools) to `ApplyMode`.
    pub fn apply_mode(apply: Option<bool>) -> ApplyMode {
        if apply.unwrap_or(false) {
            ApplyMode::Apply
        } else {
            ApplyMode::DryRun
        }
    }
}

/// Derive a dotted command label for error envelopes before command execution completes.
pub fn command_name(cmd: &Commands) -> &'static str {
    match cmd {
        Commands::List(_) => "list",
        Commands::Doctor => "doctor",
        Commands::Alias { action } => match action {
            AliasCommands::List => "alias.list",
            AliasCommands::Set { .. } => "alias.set",
            AliasCommands::Remove { .. } => "alias.remove",
        },
        Commands::Serial { action } => match action {
            SerialCommands::List => "serial.list",
            SerialCommands::Info { .. } => "serial.info",
            SerialCommands::Read(_) => "serial.read",
            SerialCommands::Write(_) => "serial.write",
            SerialCommands::Query(_) => "serial.query",
            SerialCommands::Reset(_) => "serial.reset",
            SerialCommands::Flash(_) => "serial.flash",
        },
        Commands::Flash(_) => "serial.flash",
        Commands::Usb { action } => match action {
            UsbCommands::List => "usb.list",
            UsbCommands::Info { .. } => "usb.info",
            UsbCommands::Tree => "usb.tree",
            UsbCommands::Read(_) => "usb.read",
            UsbCommands::Write(_) => "usb.write",
            UsbCommands::Control(_) => "usb.control",
        },
        Commands::Ble { action } => match action {
            BleCommands::Adapters => "ble.adapters",
            BleCommands::Scan(_) => "ble.scan",
            BleCommands::Info(_) => "ble.info",
            BleCommands::Read(_) => "ble.read",
            BleCommands::Subscribe(_) => "ble.subscribe",
            BleCommands::Write(_) => "ble.write",
        },
        Commands::Printer { action } => match action {
            PrinterCommands::List => "printer.list",
            PrinterCommands::Status { .. } => "printer.status",
            PrinterCommands::Jobs { .. } => "printer.jobs",
            PrinterCommands::Print(_) => "printer.print",
            PrinterCommands::Label(_) => "printer.label",
            PrinterCommands::Cancel(_) => "printer.cancel",
        },
        Commands::Label(_) => "printer.label",
        Commands::Mcp => "mcp",
    }
}
