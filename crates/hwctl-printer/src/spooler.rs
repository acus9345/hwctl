//! OS print spooler abstraction with native Win32 Print Spooler implementation
//! (`Win32::Graphics::Printing`) and a `#[cfg(not(windows))]` CUPS/`lp` fallback.

use hwctl_core::device::{DeviceKind, DeviceSummary};
use hwctl_core::envelope::HwResult;
use hwctl_core::traits::{PrintJobInfo, PrinterInfo, PrinterStatus};

/// Low-level OS print spooler interface (mockable in tests).
pub trait Spooler: Send + Sync {
    /// Short transport identifier reported in `PrintResult.transport` (e.g. `"winspool"`, `"cups"`).
    fn transport_name(&self) -> &'static str;
    /// Enumerate installed print queues.
    fn list_printers(&self) -> HwResult<Vec<PrinterInfo>>;
    /// Fetch detailed status for an exact printer queue name.
    fn status(&self, printer_name: &str) -> HwResult<PrinterStatus>;
    /// Enumerate queued jobs for an exact printer queue name.
    fn jobs(&self, printer_name: &str) -> HwResult<Vec<PrintJobInfo>>;
    /// Submit a RAW print document to an exact printer queue name, returning the spooler job ID if assigned.
    fn print_raw(
        &self,
        printer_name: &str,
        document_name: &str,
        payload: &[u8],
    ) -> HwResult<Option<u32>>;
    /// Cancel a queued print job by numeric ID on an exact printer queue name.
    fn cancel_job(&self, printer_name: &str, job_id: u32) -> HwResult<()>;
}

/// Return the default OS spooler implementation for the current target platform.
pub fn system_spooler() -> Box<dyn Spooler> {
    #[cfg(windows)]
    {
        Box::new(win32::Win32Spooler)
    }
    #[cfg(not(windows))]
    {
        Box::new(unix::CupsSpooler)
    }
}

/// Decode Win32 `PRINTER_STATUS_*` bitflags into a primary state, readiness boolean, and flag list.
///
/// Exposed as pure Rust so it can be unit-tested on all platforms.
pub fn decode_win32_printer_status(status_bits: u32, attributes: u32) -> (String, bool, Vec<String>) {
    const WORK_OFFLINE: u32 = 0x0000_0400; // PRINTER_ATTRIBUTE_WORK_OFFLINE
    const FLAG_TABLE: &[(u32, &str, bool)] = &[
        (0x0000_0001, "paused", false),
        (0x0000_0002, "error", false),
        (0x0000_0004, "pending_deletion", false),
        (0x0000_0008, "paper_jam", false),
        (0x0000_0010, "paper_out", false),
        (0x0000_0020, "manual_feed", false),
        (0x0000_0040, "paper_problem", false),
        (0x0000_0080, "offline", false),
        (0x0000_0100, "io_active", true),
        (0x0000_0200, "busy", true),
        (0x0000_0400, "printing", true),
        (0x0000_0800, "output_bin_full", false),
        (0x0000_1000, "not_available", false),
        (0x0000_2000, "waiting", true),
        (0x0000_4000, "processing", true),
        (0x0000_8000, "initializing", true),
        (0x0001_0000, "warming_up", true),
        (0x0002_0000, "toner_low", true),
        (0x0004_0000, "no_toner", false),
        (0x0008_0000, "page_punt", false),
        (0x0010_0000, "user_intervention", false),
        (0x0020_0000, "out_of_memory", false),
        (0x0040_0000, "door_open", false),
        (0x0080_0000, "server_unknown", false),
        (0x0100_0000, "power_save", true),
    ];

    let mut flags = Vec::new();
    let mut ready = true;

    for &(mask, name, is_still_ready) in FLAG_TABLE {
        if (status_bits & mask) != 0 {
            flags.push(name.to_string());
            if !is_still_ready {
                ready = false;
            }
        }
    }

    if (attributes & WORK_OFFLINE) != 0 {
        if !flags.iter().any(|f| f == "offline") {
            flags.push("offline".to_string());
        }
        ready = false;
    }

    let state = if flags.is_empty() {
        "ready".to_string()
    } else {
        flags[0].clone()
    };

    (state, ready, flags)
}

/// Decode Win32 `JOB_STATUS_*` bitflags into a concise status string.
pub fn decode_win32_job_status(status_bits: u32, custom_status: Option<&str>) -> String {
    if let Some(custom) = custom_status.filter(|s| !s.trim().is_empty()) {
        return custom.trim().to_string();
    }

    const JOB_FLAGS: &[(u32, &str)] = &[
        (0x0000_0001, "paused"),
        (0x0000_0002, "error"),
        (0x0000_0004, "deleting"),
        (0x0000_0008, "spooling"),
        (0x0000_0010, "printing"),
        (0x0000_0020, "offline"),
        (0x0000_0040, "paperout"),
        (0x0000_0080, "printed"),
        (0x0000_0100, "deleted"),
        (0x0000_0200, "blocked"),
        (0x0000_0400, "user_intervention"),
        (0x0000_0800, "restarting"),
        (0x0000_1000, "complete"),
        (0x0000_2000, "retained"),
    ];

    let matched: Vec<&str> = JOB_FLAGS
        .iter()
        .filter_map(|&(mask, label)| ((status_bits & mask) != 0).then_some(label))
        .collect();

    if matched.is_empty() {
        "queued".to_string()
    } else {
        matched.join(",")
    }
}

/// Returns `true` when CUPS `lpstat` reports that no printer destinations are configured.
///
/// Exposed as pure Rust so it can be unit-tested on all platforms.
pub fn is_cups_no_destinations(output: &str) -> bool {
    output.to_ascii_lowercase().contains("no destinations added")
}

/// Parse `lpstat -p` and `lpstat -d` stdout into canonical [`PrinterInfo`] entries.
///
/// Exposed as pure Rust so it can be unit-tested on all platforms.
pub fn parse_cups_printers(list_out: &str, default_out: &str) -> Vec<PrinterInfo> {
    let default_name = default_out
        .lines()
        .find_map(|line| line.split_once(':').map(|(_, rhs)| rhs.trim().to_string()));

    let mut printers = Vec::new();
    for line in list_out.lines() {
        // Format: "printer <name> is idle. ..." or "printer <name> disabled ..."
        let Some(rest) = line.strip_prefix("printer ") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let status = if line.contains("disabled") {
            "disabled"
        } else if line.contains("printing") {
            "printing"
        } else {
            "ready"
        };
        printers.push(PrinterInfo {
            id: DeviceSummary::canonical_id(DeviceKind::Printer, name),
            name: name.to_string(),
            driver: None,
            port: None,
            status: status.to_string(),
            is_default: default_name.as_deref() == Some(name),
            is_shared: false,
            location: None,
        });
    }
    printers
}

#[cfg(windows)]
mod win32 {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use hwctl_core::device::{DeviceKind, DeviceSummary};
    use hwctl_core::envelope::{HwError, HwResult};
    use hwctl_core::traits::{PrintJobInfo, PrinterInfo, PrinterStatus};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        GetLastError, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PRINTER_NAME,
    };
    use windows::Win32::Graphics::Printing::{
        ClosePrinter, EndDocPrinter, EndPagePrinter, EnumJobsW, EnumPrintersW, GetDefaultPrinterW,
        GetPrinterW, OpenPrinterW, SetJobW, StartDocPrinterW, StartPagePrinter, WritePrinter,
        DOC_INFO_1W, JOB_CONTROL_CANCEL, JOB_INFO_2W, PRINTER_ATTRIBUTE_SHARED,
        PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_2W,
    };

    use super::{decode_win32_job_status, decode_win32_printer_status, Spooler};

    /// Native Windows Print Spooler backend via `winspool.drv`.
    pub struct Win32Spooler;

    struct PrinterGuard(PRINTER_HANDLE);

    impl Drop for PrinterGuard {
        fn drop(&mut self) {
            // SAFETY: Handle was returned by a successful `OpenPrinterW` call and is closed once.
            unsafe {
                let _ = ClosePrinter(self.0);
            }
        }
    }

    struct DocGuard {
        handle: PRINTER_HANDLE,
        active: bool,
    }

    impl Drop for DocGuard {
        fn drop(&mut self) {
            if self.active {
                // SAFETY: Handle is open for the duration of DocGuard and StartDocPrinterW succeeded.
                unsafe {
                    let _ = EndDocPrinter(self.handle);
                }
            }
        }
    }

    struct PageGuard {
        handle: PRINTER_HANDLE,
        active: bool,
    }

    impl Drop for PageGuard {
        fn drop(&mut self) {
            if self.active {
                // SAFETY: Handle is open for the duration of PageGuard and StartPagePrinter succeeded.
                unsafe {
                    let _ = EndPagePrinter(self.handle);
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn pwstr_to_option(ptr: PWSTR) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Spooler populates NUL-terminated UTF-16 strings inside our owned buffer.
        let text = unsafe { ptr.to_string().ok()? };
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    fn last_win32_error_msg(op: &str) -> HwError {
        // SAFETY: `GetLastError` reads thread-local Win32 error state.
        let code = unsafe { GetLastError() };
        let io_err = std::io::Error::from_raw_os_error(code.0 as i32);
        HwError::backend("printer", format!("{op} failed (Win32 error {}): {io_err}", code.0))
    }

    fn open_printer(name: &str) -> HwResult<PrinterGuard> {
        let wide = to_wide_null(name);
        let mut handle = PRINTER_HANDLE::default();
        // SAFETY: `wide` is NUL-terminated UTF-16, `handle` is valid out-pointer.
        let res = unsafe { OpenPrinterW(PCWSTR(wide.as_ptr()), &mut handle, None) };
        if res.is_err() || handle.Value.is_null() {
            // SAFETY: Reading thread-local Win32 last error after failed Win32 API call.
            let code = unsafe { GetLastError() };
            if code == ERROR_INVALID_PRINTER_NAME {
                return Err(HwError::not_found_with_hint(
                    format!("printer '{name}' not found"),
                    "Run `hwctl printer list` to see available Windows printers.",
                ));
            }
            return Err(last_win32_error_msg(&format!("OpenPrinterW('{name}')")));
        }
        Ok(PrinterGuard(handle))
    }

    fn get_default_printer_name() -> Option<String> {
        let mut len: u32 = 0;
        // SAFETY: Querying required buffer length with `None` buffer.
        let _ = unsafe { GetDefaultPrinterW(None, &mut len) };
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` has capacity `len` UTF-16 code units.
        let ok = unsafe { GetDefaultPrinterW(Some(PWSTR(buf.as_mut_ptr())), &mut len) };
        if !ok.as_bool() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..end]);
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    }

    fn query_printer_info_2(handle: PRINTER_HANDLE, name: &str) -> HwResult<(Vec<u64>, usize)> {
        let mut needed: u32 = 0;
        // SAFETY: Probe required buffer size for PRINTER_INFO_2W.
        let _ = unsafe { GetPrinterW(handle, 2, None, &mut needed) };
        if needed == 0 {
            return Err(last_win32_error_msg(&format!("GetPrinterW('{name}') size")));
        }

        let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
        let mut aligned = vec![0u64; words];
        // SAFETY: `aligned` is 8-byte aligned and holds at least `needed` bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(aligned.as_mut_ptr().cast::<u8>(), needed as usize)
        };
        let mut written: u32 = 0;
        // SAFETY: `bytes` is a valid mutable slice of size `needed`.
        let res = unsafe { GetPrinterW(handle, 2, Some(bytes), &mut written) };
        if res.is_err() {
            return Err(last_win32_error_msg(&format!("GetPrinterW('{name}')")));
        }
        Ok((aligned, needed as usize))
    }

    impl Spooler for Win32Spooler {
        fn transport_name(&self) -> &'static str {
            "winspool"
        }

        fn list_printers(&self) -> HwResult<Vec<PrinterInfo>> {
            let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
            let mut needed: u32 = 0;
            let mut returned: u32 = 0;

            // SAFETY: Probe required byte size with `None` buffer.
            let probe =
                unsafe { EnumPrintersW(flags, PCWSTR::null(), 2, None, &mut needed, &mut returned) };
            if probe.is_ok() && needed == 0 {
                return Ok(Vec::new());
            }
            if probe.is_err() {
                // SAFETY: Read thread-local error after probe failure.
                let code = unsafe { GetLastError() };
                if code != ERROR_INSUFFICIENT_BUFFER {
                    return Err(last_win32_error_msg("EnumPrintersW(size)"));
                }
            }
            if needed == 0 {
                return Ok(Vec::new());
            }

            let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
            let mut aligned = vec![0u64; words];
            // SAFETY: `aligned` is 8-byte aligned with at least `needed` bytes.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(aligned.as_mut_ptr().cast::<u8>(), needed as usize)
            };

            // SAFETY: `bytes` is valid for `needed` bytes; Win32 writes `returned` structs.
            let res = unsafe {
                EnumPrintersW(
                    flags,
                    PCWSTR::null(),
                    2,
                    Some(bytes),
                    &mut needed,
                    &mut returned,
                )
            };
            if res.is_err() {
                return Err(last_win32_error_msg("EnumPrintersW"));
            }

            let default_name = get_default_printer_name();
            let count = returned as usize;
            let min_bytes = count.saturating_mul(std::mem::size_of::<PRINTER_INFO_2W>());
            if min_bytes > aligned.len() * std::mem::size_of::<u64>() {
                return Err(HwError::backend(
                    "printer",
                    "EnumPrintersW returned count larger than allocated buffer",
                ));
            }

            // SAFETY: `aligned` is 8-byte aligned and contains `count` initialized `PRINTER_INFO_2W` records.
            let records = unsafe {
                std::slice::from_raw_parts(aligned.as_ptr().cast::<PRINTER_INFO_2W>(), count)
            };

            let mut printers = Vec::with_capacity(count);
            for rec in records {
                let Some(name) = pwstr_to_option(rec.pPrinterName) else {
                    continue;
                };
                let (state, _ready, _flags) = decode_win32_printer_status(rec.Status, rec.Attributes);
                let is_default = default_name
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case(&name));
                let is_shared = (rec.Attributes & PRINTER_ATTRIBUTE_SHARED) != 0;

                printers.push(PrinterInfo {
                    id: DeviceSummary::canonical_id(DeviceKind::Printer, &name),
                    name,
                    driver: pwstr_to_option(rec.pDriverName),
                    port: pwstr_to_option(rec.pPortName),
                    status: state,
                    is_default,
                    is_shared,
                    location: pwstr_to_option(rec.pLocation),
                });
            }

            Ok(printers)
        }

        fn status(&self, printer_name: &str) -> HwResult<PrinterStatus> {
            let guard = open_printer(printer_name)?;
            let (aligned, buf_len) = query_printer_info_2(guard.0, printer_name)?;
            if buf_len < std::mem::size_of::<PRINTER_INFO_2W>() {
                return Err(HwError::backend(
                    "printer",
                    "GetPrinterW returned truncated PRINTER_INFO_2W buffer",
                ));
            }

            // SAFETY: `aligned` is 8-byte aligned and holds a full `PRINTER_INFO_2W`.
            let rec = unsafe { &*aligned.as_ptr().cast::<PRINTER_INFO_2W>() };
            let (state, ready, status_flags) =
                decode_win32_printer_status(rec.Status, rec.Attributes);
            let name = pwstr_to_option(rec.pPrinterName).unwrap_or_else(|| printer_name.to_string());

            Ok(PrinterStatus {
                name,
                state,
                ready,
                jobs_queued: rec.cJobs,
                status_flags,
                driver: pwstr_to_option(rec.pDriverName),
                port: pwstr_to_option(rec.pPortName),
            })
        }

        fn jobs(&self, printer_name: &str) -> HwResult<Vec<PrintJobInfo>> {
            let guard = open_printer(printer_name)?;
            let (info_buf, info_len) = query_printer_info_2(guard.0, printer_name)?;
            let expected_jobs = if info_len >= std::mem::size_of::<PRINTER_INFO_2W>() {
                // SAFETY: `info_buf` holds a valid `PRINTER_INFO_2W`.
                let rec = unsafe { &*info_buf.as_ptr().cast::<PRINTER_INFO_2W>() };
                rec.cJobs.max(64)
            } else {
                64
            };

            let mut needed: u32 = 0;
            let mut returned: u32 = 0;
            // SAFETY: Probe required buffer size for `JOB_INFO_2W` list.
            let probe = unsafe {
                EnumJobsW(
                    guard.0,
                    0,
                    expected_jobs,
                    2,
                    None,
                    &mut needed,
                    &mut returned,
                )
            };
            if probe.is_ok() && needed == 0 {
                return Ok(Vec::new());
            }
            if probe.is_err() {
                // SAFETY: Read thread-local error after probe failure.
                let code = unsafe { GetLastError() };
                if code != ERROR_INSUFFICIENT_BUFFER {
                    return Err(last_win32_error_msg(&format!(
                        "EnumJobsW('{printer_name}') size"
                    )));
                }
            }
            if needed == 0 {
                return Ok(Vec::new());
            }

            let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
            let mut aligned = vec![0u64; words];
            // SAFETY: `aligned` is 8-byte aligned with at least `needed` bytes.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(aligned.as_mut_ptr().cast::<u8>(), needed as usize)
            };

            // SAFETY: `bytes` is valid for `needed` bytes; Win32 writes `returned` `JOB_INFO_2W` structs.
            let res = unsafe {
                EnumJobsW(
                    guard.0,
                    0,
                    expected_jobs,
                    2,
                    Some(bytes),
                    &mut needed,
                    &mut returned,
                )
            };
            if res.is_err() {
                return Err(last_win32_error_msg(&format!(
                    "EnumJobsW('{printer_name}')"
                )));
            }

            let count = returned as usize;
            let min_bytes = count.saturating_mul(std::mem::size_of::<JOB_INFO_2W>());
            if min_bytes > aligned.len() * std::mem::size_of::<u64>() {
                return Err(HwError::backend(
                    "printer",
                    "EnumJobsW returned count larger than allocated buffer",
                ));
            }

            // SAFETY: `aligned` is 8-byte aligned and contains `count` initialized `JOB_INFO_2W` records.
            let records = unsafe {
                std::slice::from_raw_parts(aligned.as_ptr().cast::<JOB_INFO_2W>(), count)
            };

            let mut jobs = Vec::with_capacity(count);
            for rec in records {
                let custom = pwstr_to_option(rec.pStatus);
                let status = decode_win32_job_status(rec.Status, custom.as_deref());
                jobs.push(PrintJobInfo {
                    job_id: rec.JobId,
                    printer: pwstr_to_option(rec.pPrinterName)
                        .unwrap_or_else(|| printer_name.to_string()),
                    document: pwstr_to_option(rec.pDocument)
                        .unwrap_or_else(|| "<untitled>".to_string()),
                    status,
                    owner: pwstr_to_option(rec.pUserName),
                    pages_printed: rec.PagesPrinted,
                    total_pages: rec.TotalPages,
                    size_bytes: Some(u64::from(rec.Size)),
                });
            }

            Ok(jobs)
        }

        fn print_raw(
            &self,
            printer_name: &str,
            document_name: &str,
            payload: &[u8],
        ) -> HwResult<Option<u32>> {
            let guard = open_printer(printer_name)?;
            let mut doc_name_w = to_wide_null(document_name);
            let mut datatype_w = to_wide_null("RAW");

            let doc_info = DOC_INFO_1W {
                pDocName: PWSTR(doc_name_w.as_mut_ptr()),
                pOutputFile: PWSTR::null(),
                pDatatype: PWSTR(datatype_w.as_mut_ptr()),
            };

            // SAFETY: `guard.0` is open and `doc_info` points to live NUL-terminated UTF-16 buffers.
            let job_id = unsafe { StartDocPrinterW(guard.0, 1, &doc_info) };
            if job_id == 0 {
                return Err(last_win32_error_msg(&format!(
                    "StartDocPrinterW('{printer_name}')"
                )));
            }
            let mut doc_guard = DocGuard {
                handle: guard.0,
                active: true,
            };

            // SAFETY: Document started on open printer handle.
            let page_ok = unsafe { StartPagePrinter(guard.0) };
            if !page_ok.as_bool() {
                return Err(last_win32_error_msg(&format!(
                    "StartPagePrinter('{printer_name}')"
                )));
            }
            let mut page_guard = PageGuard {
                handle: guard.0,
                active: true,
            };

            let mut offset = 0usize;
            while offset < payload.len() {
                let remaining = &payload[offset..];
                let chunk_len = remaining.len().min(u32::MAX as usize) as u32;
                let mut written: u32 = 0;
                // SAFETY: `remaining.as_ptr()` is valid for `chunk_len` bytes.
                let ok = unsafe {
                    WritePrinter(
                        guard.0,
                        remaining.as_ptr().cast(),
                        chunk_len,
                        &mut written,
                    )
                };
                if !ok.as_bool() {
                    return Err(last_win32_error_msg(&format!(
                        "WritePrinter('{printer_name}')"
                    )));
                }
                if written == 0 {
                    return Err(HwError::backend(
                        "printer",
                        format!("WritePrinter('{printer_name}') wrote 0 bytes"),
                    ));
                }
                offset += written as usize;
            }

            page_guard.active = false;
            // SAFETY: Ending the started page on open handle.
            let end_page = unsafe { EndPagePrinter(guard.0) };
            if !end_page.as_bool() {
                return Err(last_win32_error_msg(&format!(
                    "EndPagePrinter('{printer_name}')"
                )));
            }

            doc_guard.active = false;
            // SAFETY: Ending the started document on open handle.
            let end_doc = unsafe { EndDocPrinter(guard.0) };
            if !end_doc.as_bool() {
                return Err(last_win32_error_msg(&format!(
                    "EndDocPrinter('{printer_name}')"
                )));
            }

            Ok(Some(job_id))
        }

        fn cancel_job(&self, printer_name: &str, job_id: u32) -> HwResult<()> {
            let guard = open_printer(printer_name)?;
            // SAFETY: `guard.0` is an open printer handle; level 0 with `None` executes `JOB_CONTROL_CANCEL`.
            let ok = unsafe { SetJobW(guard.0, job_id, 0, None, JOB_CONTROL_CANCEL) };
            if !ok.as_bool() {
                return Err(last_win32_error_msg(&format!(
                    "SetJobW('{printer_name}', job_id={job_id}, CANCEL)"
                )));
            }
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod unix {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    use hwctl_core::envelope::{HwError, HwResult};
    use hwctl_core::traits::{PrintJobInfo, PrinterInfo, PrinterStatus};

    use super::{is_cups_no_destinations, parse_cups_printers, Spooler};

    /// CUPS / `lp` CLI fallback for Linux and macOS.
    pub struct CupsSpooler;

    fn validate_cups_name(name: &str) -> HwResult<()> {
        if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
            return Err(HwError::invalid_input(format!(
                "invalid CUPS printer queue name '{name}'"
            )));
        }
        Ok(())
    }

    fn run_cmd(bin: &str, args: &[&str]) -> HwResult<String> {
        let output = Command::new(bin).args(args).output().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                HwError::unsupported(
                    format!("CUPS tool '{bin}' not found"),
                    Some("Install CUPS client tools or target a printer directly via tcp://host:9100 or file://path.".to_string()),
                )
            } else {
                HwError::Io {
                    message: format!("failed executing '{bin}': {err}"),
                    source: Some(err),
                }
            }
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            } else {
                stderr
            };
            return Err(HwError::backend(
                "printer",
                format!("'{bin}' exited with {}: {detail}", output.status),
            ));
        }

        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    impl Spooler for CupsSpooler {
        fn transport_name(&self) -> &'static str {
            "cups"
        }

        fn list_printers(&self) -> HwResult<Vec<PrinterInfo>> {
            let default_out = run_cmd("lpstat", &["-d"]).unwrap_or_default();
            let list_out = match run_cmd("lpstat", &["-p"]) {
                Ok(out) => out,
                Err(HwError::Backend { ref message, .. }) if is_cups_no_destinations(message) => {
                    return Ok(Vec::new());
                }
                Err(err) => return Err(err),
            };
            Ok(parse_cups_printers(&list_out, &default_out))
        }

        fn status(&self, printer_name: &str) -> HwResult<PrinterStatus> {
            validate_cups_name(printer_name)?;
            let out = run_cmd("lpstat", &["-p", printer_name])?;
            let jobs = self.jobs(printer_name).unwrap_or_default();
            let disabled = out.contains("disabled");
            let state = if disabled {
                "disabled"
            } else if out.contains("printing") {
                "printing"
            } else {
                "ready"
            };
            Ok(PrinterStatus {
                name: printer_name.to_string(),
                state: state.to_string(),
                ready: !disabled,
                jobs_queued: jobs.len() as u32,
                status_flags: if disabled {
                    vec!["disabled".to_string()]
                } else {
                    Vec::new()
                },
                driver: None,
                port: None,
            })
        }

        fn jobs(&self, printer_name: &str) -> HwResult<Vec<PrintJobInfo>> {
            validate_cups_name(printer_name)?;
            let out = run_cmd("lpstat", &["-o", printer_name])?;
            let mut jobs = Vec::new();
            for line in out.lines() {
                let mut parts = line.split_whitespace();
                let Some(id_token) = parts.next() else {
                    continue;
                };
                let job_id = id_token
                    .rsplit_once('-')
                    .and_then(|(_, n)| n.parse::<u32>().ok())
                    .unwrap_or(0);
                if job_id == 0 {
                    continue;
                }
                let owner = parts.next().map(ToString::to_string);
                let size_bytes = parts.next().and_then(|s| s.parse::<u64>().ok());
                jobs.push(PrintJobInfo {
                    job_id,
                    printer: printer_name.to_string(),
                    document: id_token.to_string(),
                    status: "queued".to_string(),
                    owner,
                    pages_printed: 0,
                    total_pages: 0,
                    size_bytes,
                });
            }
            Ok(jobs)
        }

        fn print_raw(
            &self,
            printer_name: &str,
            document_name: &str,
            payload: &[u8],
        ) -> HwResult<Option<u32>> {
            validate_cups_name(printer_name)?;
            let safe_doc = if document_name.is_empty()
                || document_name.starts_with('-')
                || document_name.chars().any(char::is_control)
            {
                "hwctl"
            } else {
                document_name
            };
            let mut child = Command::new("lp")
                .args(["-d", printer_name, "-o", "raw", "-t", safe_doc, "--", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        HwError::unsupported(
                            "CUPS tool 'lp' not found",
                            Some("Install CUPS client tools or target a printer via tcp://host:9100 or file://path.".to_string()),
                        )
                    } else {
                        HwError::Io {
                            message: format!("failed spawning 'lp': {err}"),
                            source: Some(err),
                        }
                    }
                })?;

            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(payload)?;
            }
            let output = child.wait_with_output()?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(HwError::backend(
                    "printer",
                    format!("lp exited with {}: {stderr}", output.status),
                ));
            }

            // Parse "request id is <printer>-<id> (...)" if present.
            let stdout = String::from_utf8_lossy(&output.stdout);
            let job_id = stdout
                .split_whitespace()
                .find_map(|tok| tok.rsplit_once('-').and_then(|(_, n)| n.parse::<u32>().ok()));
            Ok(job_id)
        }

        fn cancel_job(&self, printer_name: &str, job_id: u32) -> HwResult<()> {
            validate_cups_name(printer_name)?;
            let job_spec = format!("{printer_name}-{job_id}");
            run_cmd("cancel", &["--", &job_spec])?;
            Ok(())
        }
    }
}
