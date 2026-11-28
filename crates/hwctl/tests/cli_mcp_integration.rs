use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use hwctl_core::envelope::{exit_codes, ENVELOPE_VERSION};
use serde_json::{json, Value};
use tempfile::tempdir;

fn hwctl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_hwctl")
}

fn run_hwctl(args: &[&str], config_path: Option<&Path>, extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(hwctl_bin());
    if let Some(cfg) = config_path {
        cmd.arg("--config").arg(cfg);
    }
    cmd.args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to execute hwctl binary")
}

fn parse_stdout_json(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not valid JSON ({e}):\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn make_valid_uf2_bytes() -> Vec<u8> {
    let mut block = vec![0u8; 512];
    block[0..4].copy_from_slice(&0x0A32_4655u32.to_le_bytes()); // UF2 magic 0
    block[4..8].copy_from_slice(&0x9E5D_5157u32.to_le_bytes()); // UF2 magic 1
    block[24..28].copy_from_slice(&1u32.to_le_bytes()); // num blocks = 1
    block[508..512].copy_from_slice(&0x0AB1_6F30u32.to_le_bytes()); // UF2 magic end
    block
}

fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

#[test]
fn cli_list_and_doctor_emit_valid_v1_json_envelopes() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");

    let list_out = run_hwctl(&["list", "--json"], Some(&cfg), &[]);
    assert!(
        list_out.status.success(),
        "list failed: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let list_json = parse_stdout_json(&list_out);
    assert_eq!(list_json["v"], ENVELOPE_VERSION);
    assert_eq!(list_json["ok"], true);
    assert_eq!(list_json["command"], "list");
    assert_eq!(list_json["dry_run"], false);
    assert!(list_json["data"].is_array());
    assert!(list_json["warnings"].is_array());

    // HWCTL_JSON=1 environment variable also activates JSON output
    let doctor_out = run_hwctl(&["doctor"], Some(&cfg), &[("HWCTL_JSON", "1")]);
    assert!(
        doctor_out.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doctor_out.stderr)
    );
    let doc_json = parse_stdout_json(&doctor_out);
    assert_eq!(doc_json["v"], ENVELOPE_VERSION);
    assert_eq!(doc_json["ok"], true);
    assert_eq!(doc_json["command"], "doctor");
    assert_eq!(doc_json["dry_run"], false);
    assert!(doc_json["data"]["serial"].is_object());
    assert!(doc_json["data"]["usb"].is_object());
    assert!(doc_json["data"]["ble"].is_object());
    assert!(doc_json["data"]["printer"].is_object());
    assert!(doc_json["data"]["flash_tools"].is_array());
}

#[test]
fn cli_alias_round_trip_and_target_expansion() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("nested").join("config.toml");
    let out_zpl = dir.path().join("aliased.zpl");
    let target_uri = file_uri(&out_zpl);

    // Initially empty
    let list0 = parse_stdout_json(&run_hwctl(&["alias", "list", "--json"], Some(&cfg), &[]));
    assert_eq!(list0["ok"], true);
    assert_eq!(list0["data"]["aliases"], json!({}));

    // Set alias pointing to a file:// label sink
    let set_out = run_hwctl(
        &["alias", "set", "lab_sink", &target_uri, "--json"],
        Some(&cfg),
        &[],
    );
    assert!(set_out.status.success());
    let set_json = parse_stdout_json(&set_out);
    assert_eq!(set_json["ok"], true);
    assert_eq!(set_json["data"]["name"], "lab_sink");

    // List confirms persistence
    let list1 = parse_stdout_json(&run_hwctl(&["alias", "list", "--json"], Some(&cfg), &[]));
    assert_eq!(list1["data"]["aliases"]["lab_sink"], target_uri);

    // Use alias directly with `hwctl label` (dry-run does not create file)
    let dry = run_hwctl(
        &[
            "label",
            "lab_sink",
            "--lang",
            "zpl",
            "--title",
            "Aliased Label",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(dry.status.success());
    let dry_json = parse_stdout_json(&dry);
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["dry_run"], true);
    assert!(!out_zpl.exists());

    // Remove alias
    let rm_out = run_hwctl(&["alias", "remove", "lab_sink", "--json"], Some(&cfg), &[]);
    assert!(rm_out.status.success());
    let rm_json = parse_stdout_json(&rm_out);
    assert_eq!(rm_json["data"]["removed"], true);

    let list2 = parse_stdout_json(&run_hwctl(&["alias", "list", "--json"], Some(&cfg), &[]));
    assert_eq!(list2["data"]["aliases"], json!({}));
}

#[test]
fn cli_mutating_commands_default_to_dry_run_without_touching_hardware() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");

    // serial write dry-run
    let sw = run_hwctl(
        &[
            "serial",
            "write",
            "COM99",
            "--utf8",
            "AT+GMR",
            "--newline",
            "crlf",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(sw.status.success());
    let sw_json = parse_stdout_json(&sw);
    assert_eq!(sw_json["ok"], true);
    assert_eq!(sw_json["command"], "serial.write");
    assert_eq!(sw_json["dry_run"], true);
    assert_eq!(sw_json["data"]["bytes_written"], 0);
    assert!(sw_json["data"]["preview"].is_object());

    // serial query dry-run
    let sq = run_hwctl(
        &["serial", "query", "COM99", "--send", "PING", "--json"],
        Some(&cfg),
        &[],
    );
    assert!(sq.status.success());
    let sq_json = parse_stdout_json(&sq);
    assert_eq!(sq_json["dry_run"], true);
    assert_eq!(sq_json["command"], "serial.query");

    // serial reset dry-run
    let sr = run_hwctl(
        &[
            "serial",
            "reset",
            "COM99",
            "--mode",
            "1200-touch",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(sr.status.success());
    let sr_json = parse_stdout_json(&sr);
    assert_eq!(sr_json["dry_run"], true);
    assert_eq!(sr_json["command"], "serial.reset");

    // ble write dry-run (never opens radio)
    let bw = run_hwctl(
        &[
            "ble",
            "write",
            "ble:aa:bb:cc:dd:ee:ff",
            "--char",
            "battery",
            "--hex",
            "01",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(bw.status.success());
    let bw_json = parse_stdout_json(&bw);
    assert_eq!(bw_json["ok"], true);
    assert_eq!(bw_json["command"], "ble.write");
    assert_eq!(bw_json["dry_run"], true);
    assert_eq!(bw_json["data"]["bytes_written"], 0);
    assert!(bw_json["data"]["preview"].is_object());
}

#[test]
fn cli_label_file_dry_run_vs_apply_and_confirm() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");
    let zpl_path = dir.path().join("board.zpl");
    let zpl_uri = file_uri(&zpl_path);

    // Dry-run writes nothing
    let dry = run_hwctl(
        &[
            "label",
            &zpl_uri,
            "--lang",
            "zpl",
            "--title",
            "ESP32-S3",
            "--text",
            "Sensor Node #4",
            "--qr",
            "https://qlinter.org",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(dry.status.success());
    let dry_json = parse_stdout_json(&dry);
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["command"], "printer.label");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["data"]["bytes_sent"], 0);
    assert!(!zpl_path.exists());

    // --apply writes valid ZPL II payload atomically
    let applied = run_hwctl(
        &[
            "label",
            &zpl_uri,
            "--lang",
            "zpl",
            "--title",
            "ESP32-S3",
            "--text",
            "Sensor Node #4",
            "--qr",
            "https://qlinter.org",
            "--apply",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(applied.status.success());
    let applied_json = parse_stdout_json(&applied);
    assert_eq!(applied_json["ok"], true);
    assert_eq!(applied_json["dry_run"], false);
    assert!(applied_json["data"]["bytes_sent"].as_u64().unwrap() > 0);

    let contents = fs::read_to_string(&zpl_path).unwrap();
    assert!(contents.starts_with("^XA"));
    assert!(contents.contains("ESP32-S3"));
    assert!(contents.contains("https://qlinter.org"));
    assert!(contents.trim_end().ends_with("^XZ"));

    // --confirm alias also executes
    let txt_path = dir.path().join("confirm.txt");
    let txt_uri = file_uri(&txt_path);
    let confirmed = run_hwctl(
        &[
            "printer",
            "label",
            &txt_uri,
            "--lang",
            "text",
            "--title",
            "Confirm Check",
            "--confirm",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(confirmed.status.success());
    assert!(txt_path.exists());
}

#[test]
fn cli_flash_uf2_temp_drive_dry_run_vs_apply() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");

    // Fake UF2 bootloader drive directory
    let uf2_drive = dir.path().join("RPI-RP2");
    fs::create_dir_all(&uf2_drive).unwrap();
    fs::write(
        uf2_drive.join("INFO_UF2.TXT"),
        "UF2 Bootloader v3.0\r\nModel: Raspberry Pi RP2\r\nBoard-ID: RPI-RP2\r\n",
    )
    .unwrap();

    // Valid 512-byte UF2 firmware fixture
    let fw_path = dir.path().join("blink.uf2");
    let fw_bytes = make_valid_uf2_bytes();
    fs::write(&fw_path, &fw_bytes).unwrap();

    let drive_str = uf2_drive.to_string_lossy().to_string();
    let fw_str = fw_path.to_string_lossy().to_string();
    let copied_dest: PathBuf = uf2_drive.join("blink.uf2");

    // Dry-run builds plan with SHA-256 and copies nothing
    let dry = run_hwctl(
        &[
            "flash",
            &drive_str,
            "--firmware",
            &fw_str,
            "--tool",
            "uf2",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(
        dry.status.success(),
        "flash dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json = parse_stdout_json(&dry);
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["command"], "serial.flash");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["data"]["executed"], false);
    assert_eq!(dry_json["data"]["plan"]["firmware_size_bytes"], 512);
    assert_eq!(
        dry_json["data"]["plan"]["firmware_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert!(!copied_dest.exists());

    // --apply copies the UF2 file into the verified temp drive
    let applied = run_hwctl(
        &[
            "flash",
            &drive_str,
            "--firmware",
            &fw_str,
            "--tool",
            "uf2",
            "--apply",
            "--json",
        ],
        Some(&cfg),
        &[],
    );
    assert!(
        applied.status.success(),
        "flash apply failed: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json = parse_stdout_json(&applied);
    assert_eq!(applied_json["ok"], true);
    assert_eq!(applied_json["dry_run"], false);
    assert_eq!(applied_json["data"]["executed"], true);
    assert_eq!(fs::read(&copied_dest).unwrap(), fw_bytes);
}

#[test]
fn cli_error_envelope_and_exit_code() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");

    let out = run_hwctl(
        &["serial", "info", "COM_DEFINITELY_MISSING_999", "--json"],
        Some(&cfg),
        &[],
    );
    assert_eq!(out.status.code(), Some(exit_codes::NOT_FOUND));
    let err_json = parse_stdout_json(&out);
    assert_eq!(err_json["v"], ENVELOPE_VERSION);
    assert_eq!(err_json["ok"], false);
    assert_eq!(err_json["command"], "serial.info");
    assert_eq!(err_json["error"]["code"], "NOT_FOUND");
}

#[test]
fn mcp_stdio_initialize_tools_list_and_dry_run_apply_calls() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");
    let label_path = dir.path().join("mcp_label.zpl");
    let label_uri = file_uri(&label_path);

    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1.0" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "hw_doctor",
                "arguments": {}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "printer_label",
                "arguments": {
                    "target": label_uri,
                    "lang": "zpl",
                    "title": "MCP Dry Run"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "serial_write",
                "arguments": {
                    "target": "COM99",
                    "utf8": "AT"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "printer_label",
                "arguments": {
                    "target": label_uri,
                    "lang": "zpl",
                    "title": "MCP Applied",
                    "apply": true
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "nonexistent/method"
        }),
    ];

    let mut child = Command::new(hwctl_bin())
        .arg("--config")
        .arg(&cfg)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn hwctl mcp");

    {
        let mut stdin = child.stdin.take().unwrap();
        for req in &requests {
            writeln!(stdin, "{req}").unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "hwctl mcp failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let responses: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("invalid JSON-RPC response line"))
        .collect();

    // 8 requests with ids (notification produces no response)
    assert_eq!(responses.len(), 8);

    // 1: initialize
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "hwctl");
    assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");

    // 2: ping
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"], json!({}));

    // 3: tools/list
    assert_eq!(responses[2]["id"], 3);
    let tools = responses[2]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for expected in [
        "hw_list",
        "hw_doctor",
        "serial_list",
        "serial_read",
        "serial_write",
        "serial_flash",
        "usb_list",
        "usb_tree",
        "usb_write",
        "ble_adapters",
        "ble_read",
        "ble_write",
        "printer_list",
        "printer_label",
    ] {
        assert!(names.contains(&expected), "missing MCP tool '{expected}'");
    }

    // 4: hw_doctor
    assert_eq!(responses[3]["id"], 4);
    assert_eq!(responses[3]["result"]["isError"], false);
    assert_eq!(responses[3]["result"]["structuredContent"]["ok"], true);
    assert_eq!(
        responses[3]["result"]["structuredContent"]["command"],
        "doctor"
    );

    // 5: printer_label dry-run
    assert_eq!(responses[4]["id"], 5);
    assert_eq!(responses[4]["result"]["isError"], false);
    assert_eq!(
        responses[4]["result"]["structuredContent"]["dry_run"],
        true
    );

    // 6: serial_write dry-run
    assert_eq!(responses[5]["id"], 6);
    assert_eq!(responses[5]["result"]["isError"], false);
    assert_eq!(
        responses[5]["result"]["structuredContent"]["dry_run"],
        true
    );

    // 7: printer_label with apply: true
    assert_eq!(responses[6]["id"], 7);
    assert_eq!(responses[6]["result"]["isError"], false);
    assert_eq!(
        responses[6]["result"]["structuredContent"]["dry_run"],
        false
    );
    let written = fs::read_to_string(&label_path).unwrap();
    assert!(written.contains("MCP Applied"));

    // 8: unknown method returns -32601
    assert_eq!(responses[7]["id"], 8);
    assert_eq!(responses[7]["error"]["code"], -32601);
}

#[test]
fn mcp_oversized_line_drains_safely_and_recovers_next_frame_and_invalid_object_returns_32600() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");

    let mut child = Command::new(hwctl_bin())
        .arg("--config")
        .arg(&cfg)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn hwctl mcp");

    {
        let mut stdin = child.stdin.take().unwrap();
        // 1. Oversized line > 4 MiB (5 MiB of 'a' + newline)
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..80 {
            stdin.write_all(&chunk).unwrap();
        }
        stdin.write_all(b"\n").unwrap();

        // 2. Invalid JSON-RPC object with no method and no id -> must return -32600 with id: null
        writeln!(stdin, "{{}}").unwrap();

        // 3. Valid ping request immediately after -> proves framing recovered cleanly
        writeln!(
            stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" })
        )
        .unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "hwctl mcp failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let responses: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("invalid JSON-RPC response line"))
        .collect();

    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["id"], Value::Null);
    assert_eq!(responses[0]["error"]["code"], -32600);
    assert_eq!(responses[1]["id"], Value::Null);
    assert_eq!(responses[1]["error"]["code"], -32600);
    assert_eq!(responses[2]["id"], 99);
    assert_eq!(responses[2]["result"], json!({}));
}

#[test]
fn cli_list_ble_adapter_id_is_not_double_prefixed() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("config.toml");

    let out = run_hwctl(&["list", "--kind", "ble", "--json"], Some(&cfg), &[]);
    assert!(out.status.success());
    let json = parse_stdout_json(&out);
    let devices = json["data"].as_array().unwrap();
    for dev in devices {
        let id = dev["id"].as_str().unwrap();
        assert!(
            !id.contains("ble-adapter:"),
            "BLE adapter ID should not be double-prefixed: {id}"
        );
    }
}
