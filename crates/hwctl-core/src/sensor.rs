//! Structured sensor payload parser supporting `auto`, `json`, `kv`, `csv`,
//! `lines`, and `hex` modes.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::envelope::{HwError, HwResult};

/// Parsing mode for sensor streams and serial/BLE payloads.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ParseMode {
    #[default]
    Auto,
    Json,
    Kv,
    Csv,
    Lines,
    Hex,
}

impl ParseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Json => "json",
            Self::Kv => "kv",
            Self::Csv => "csv",
            Self::Lines => "lines",
            Self::Hex => "hex",
        }
    }
}

impl fmt::Display for ParseMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ParseMode {
    type Err = HwError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "json" | "jsonl" | "ndjson" => Ok(Self::Json),
            "kv" | "keyvalue" => Ok(Self::Kv),
            "csv" => Ok(Self::Csv),
            "lines" | "line" | "text" => Ok(Self::Lines),
            "hex" | "raw" => Ok(Self::Hex),
            other => Err(HwError::invalid_input_with_hint(
                format!("unknown parse mode '{other}'"),
                "Expected one of: auto, json, kv, csv, lines, hex.",
            )),
        }
    }
}

/// Individual parsed record from a sensor payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SensorReading {
    pub format: ParseMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub raw: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Complete result of parsing a raw sensor byte payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ParsedSensorPayload {
    pub requested_mode: ParseMode,
    pub detected_mode: ParseMode,
    pub readings: Vec<SensorReading>,
}

/// Parse raw sensor bytes according to `mode` (or auto-detect when `ParseMode::Auto`).
pub fn parse_sensor_payload(bytes: &[u8], mode: ParseMode) -> HwResult<ParsedSensorPayload> {
    match mode {
        ParseMode::Hex => Ok(ParsedSensorPayload {
            requested_mode: mode,
            detected_mode: ParseMode::Hex,
            readings: parse_hex(bytes),
        }),
        ParseMode::Lines => {
            let text = String::from_utf8_lossy(bytes);
            Ok(ParsedSensorPayload {
                requested_mode: mode,
                detected_mode: ParseMode::Lines,
                readings: parse_lines(&text),
            })
        }
        ParseMode::Json => {
            let text = std::str::from_utf8(bytes)
                .map_err(|e| HwError::invalid_input(format!("payload is not valid UTF-8 for JSON: {e}")))?;
            let readings = parse_json(text)?;
            Ok(ParsedSensorPayload {
                requested_mode: mode,
                detected_mode: ParseMode::Json,
                readings,
            })
        }
        ParseMode::Kv => {
            let text = std::str::from_utf8(bytes)
                .map_err(|e| HwError::invalid_input(format!("payload is not valid UTF-8 for KV: {e}")))?;
            let readings = parse_kv(text)?;
            Ok(ParsedSensorPayload {
                requested_mode: mode,
                detected_mode: ParseMode::Kv,
                readings,
            })
        }
        ParseMode::Csv => {
            let text = std::str::from_utf8(bytes)
                .map_err(|e| HwError::invalid_input(format!("payload is not valid UTF-8 for CSV: {e}")))?;
            let readings = parse_csv(text)?;
            Ok(ParsedSensorPayload {
                requested_mode: mode,
                detected_mode: ParseMode::Csv,
                readings,
            })
        }
        ParseMode::Auto => parse_auto(bytes),
    }
}

fn parse_auto(bytes: &[u8]) -> HwResult<ParsedSensorPayload> {
    if bytes.is_empty() {
        return Ok(ParsedSensorPayload {
            requested_mode: ParseMode::Auto,
            detected_mode: ParseMode::Lines,
            readings: Vec::new(),
        });
    }

    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(ParsedSensorPayload {
            requested_mode: ParseMode::Auto,
            detected_mode: ParseMode::Hex,
            readings: parse_hex(bytes),
        });
    };

    if !is_likely_text(text) {
        return Ok(ParsedSensorPayload {
            requested_mode: ParseMode::Auto,
            detected_mode: ParseMode::Hex,
            readings: parse_hex(bytes),
        });
    }

    if let Ok(readings) = parse_json(text) {
        if !readings.is_empty() {
            return Ok(ParsedSensorPayload {
                requested_mode: ParseMode::Auto,
                detected_mode: ParseMode::Json,
                readings,
            });
        }
    }

    if let Ok(readings) = parse_kv(text) {
        if !readings.is_empty() {
            return Ok(ParsedSensorPayload {
                requested_mode: ParseMode::Auto,
                detected_mode: ParseMode::Kv,
                readings,
            });
        }
    }

    if looks_like_csv(text) {
        if let Ok(readings) = parse_csv(text) {
            if !readings.is_empty() {
                return Ok(ParsedSensorPayload {
                    requested_mode: ParseMode::Auto,
                    detected_mode: ParseMode::Csv,
                    readings,
                });
            }
        }
    }

    Ok(ParsedSensorPayload {
        requested_mode: ParseMode::Auto,
        detected_mode: ParseMode::Lines,
        readings: parse_lines(text),
    })
}

fn is_likely_text(text: &str) -> bool {
    text.chars()
        .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
}

fn parse_hex(bytes: &[u8]) -> Vec<SensorReading> {
    let encoded = hex::encode(bytes);
    let mut fields = BTreeMap::new();
    fields.insert("bytes_len".to_string(), Value::from(bytes.len() as u64));
    fields.insert("hex".to_string(), Value::String(encoded.clone()));
    vec![SensorReading {
        format: ParseMode::Hex,
        line: None,
        raw: encoded.clone(),
        fields,
        value: Some(Value::String(encoded)),
    }]
}

fn parse_lines(text: &str) -> Vec<SensorReading> {
    text.lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.is_empty() {
                return None;
            }
            Some(SensorReading {
                format: ParseMode::Lines,
                line: Some(idx + 1),
                raw: trimmed.to_string(),
                fields: BTreeMap::new(),
                value: Some(Value::String(trimmed.to_string())),
            })
        })
        .collect()
}

fn parse_json(text: &str) -> HwResult<Vec<SensorReading>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    // First try parsing the entire payload as one JSON document (object or array).
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        if val.is_object() || val.is_array() {
            return Ok(vec![json_value_to_reading(None, trimmed, val)]);
        }
    }

    // Otherwise try NDJSON (one JSON object/array per non-empty line).
    let mut readings = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let val = serde_json::from_str::<Value>(l).map_err(|e| {
            HwError::invalid_input(format!("invalid JSON on line {}: {e}", idx + 1))
        })?;
        if !val.is_object() && !val.is_array() {
            return Err(HwError::invalid_input(format!(
                "line {} is a JSON scalar, not an object or array",
                idx + 1
            )));
        }
        readings.push(json_value_to_reading(Some(idx + 1), l, val));
    }

    if readings.is_empty() {
        return Err(HwError::invalid_input("no JSON readings found"));
    }

    Ok(readings)
}

fn json_value_to_reading(line: Option<usize>, raw: &str, val: Value) -> SensorReading {
    let mut fields = BTreeMap::new();
    if let Value::Object(ref map) = val {
        for (k, v) in map {
            fields.insert(k.clone(), v.clone());
        }
    }
    SensorReading {
        format: ParseMode::Json,
        line,
        raw: raw.to_string(),
        fields,
        value: Some(val),
    }
}

fn parse_kv(text: &str) -> HwResult<Vec<SensorReading>> {
    let mut readings = Vec::new();
    let mut non_empty_lines = 0usize;

    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        non_empty_lines += 1;

        let fields = parse_kv_line(trimmed).ok_or_else(|| {
            HwError::invalid_input(format!(
                "line {} could not be parsed as key=value pairs: '{trimmed}'",
                idx + 1
            ))
        })?;

        let value = Value::Object(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
        readings.push(SensorReading {
            format: ParseMode::Kv,
            line: Some(idx + 1),
            raw: trimmed.to_string(),
            fields,
            value: Some(value),
        });
    }

    if non_empty_lines == 0 {
        return Ok(Vec::new());
    }

    Ok(readings)
}

/// Parse a single KV line such as `temp=23.5 hum=61.2 status="ok"` or `temp: 23.5, hum: 61.2`.
fn parse_kv_line(line: &str) -> Option<BTreeMap<String, Value>> {
    let tokens = split_kv_tokens(line);
    if tokens.is_empty() {
        return None;
    }

    let mut map = BTreeMap::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].trim_end_matches([',', ';']);
        if token.is_empty() {
            i += 1;
            continue;
        }

        // Handle `key: value` where space separates `:` from value.
        if let Some(key) = token.strip_suffix(':') {
            if is_valid_kv_key(key) && i + 1 < tokens.len() {
                let val_tok = tokens[i + 1].trim_end_matches([',', ';']);
                map.insert(key.to_string(), coerce_scalar(unquote(val_tok)));
                i += 2;
                continue;
            }
            return None;
        }

        if let Some((key, val)) = split_kv_pair(token) {
            map.insert(key.to_string(), coerce_scalar(unquote(val)));
            i += 1;
            continue;
        }

        return None;
    }

    if map.is_empty() {
        None
    } else {
        Some(map)
    }
}

fn split_kv_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut quote_char = '"';
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if c == quote_char {
                in_quotes = false;
                current.push(c);
            } else {
                current.push(c);
            }
        } else if c == '"' || c == '\'' {
            in_quotes = true;
            quote_char = c;
            current.push(c);
        } else if c.is_whitespace() || c == ',' || c == ';' {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn split_kv_pair(token: &str) -> Option<(&str, &str)> {
    // Prefer '=' over ':' so values containing ':' (timestamps, URLs) stay intact.
    if let Some((k, v)) = token.split_once('=') {
        if is_valid_kv_key(k) && !v.is_empty() {
            return Some((k, v));
        }
        return None;
    }
    if token.contains("://") {
        return None;
    }
    if let Some((k, v)) = token.split_once(':') {
        if is_valid_kv_key(k) && !v.is_empty() {
            return Some((k, v));
        }
    }
    None
}

fn is_valid_kv_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn unquote(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn looks_like_csv(text: &str) -> bool {
    let rows: Vec<Vec<String>> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(split_csv_row)
        .collect();
    if rows.is_empty() {
        return false;
    }
    let cols = rows[0].len();
    if cols < 2 {
        return false;
    }
    if !rows.iter().all(|r| r.len() == cols) {
        return false;
    }
    // Single-line CSV requires at least 3 columns OR at least one numeric cell to avoid
    // misclassifying normal prose sentences containing a comma.
    if rows.len() == 1 {
        return cols >= 3 || rows[0].iter().any(|cell| is_numeric_or_bool(cell));
    }
    true
}

struct CsvRow<'a> {
    line_no: usize,
    raw: &'a str,
    cells: Vec<String>,
}

fn parse_csv(text: &str) -> HwResult<Vec<SensorReading>> {
    let raw_lines: Vec<(usize, &str)> = text
        .lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let t = l.trim();
            if t.is_empty() {
                None
            } else {
                Some((i + 1, t))
            }
        })
        .collect();

    if raw_lines.is_empty() {
        return Ok(Vec::new());
    }

    let parsed_rows: Vec<CsvRow<'_>> = raw_lines
        .into_iter()
        .map(|(line_no, raw)| CsvRow {
            line_no,
            raw,
            cells: split_csv_row(raw),
        })
        .collect();

    let col_count = parsed_rows[0].cells.len();
    if col_count < 2 {
        return Err(HwError::invalid_input(
            "CSV payload must have at least 2 comma-separated columns",
        ));
    }

    let has_header = parsed_rows.len() >= 2
        && parsed_rows[0]
            .cells
            .iter()
            .all(|cell| !cell.is_empty() && !is_numeric_or_bool(cell) && is_valid_header_cell(cell));

    let (headers, data_rows): (Vec<String>, &[CsvRow<'_>]) = if has_header {
        (parsed_rows[0].cells.clone(), &parsed_rows[1..])
    } else {
        (
            (0..col_count).map(|i| format!("col_{i}")).collect(),
            &parsed_rows[..],
        )
    };

    let mut readings = Vec::with_capacity(data_rows.len());
    for row in data_rows {
        let mut fields = BTreeMap::new();
        for (idx, cell) in row.cells.iter().enumerate() {
            let key = headers
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("col_{idx}"));
            fields.insert(key, coerce_scalar(cell));
        }
        let value = Value::Object(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
        readings.push(SensorReading {
            format: ParseMode::Csv,
            line: Some(row.line_no),
            raw: row.raw.to_string(),
            fields,
            value: Some(value),
        });
    }

    Ok(readings)
}

fn split_csv_row(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(c);
            }
        } else if c == '"' && current.trim().is_empty() {
            current.clear();
            in_quotes = true;
        } else if c == ',' {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(c);
        }
    }
    cells.push(current.trim().to_string());
    cells
}

fn is_valid_header_cell(cell: &str) -> bool {
    let trimmed = cell.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '))
}

fn is_numeric_or_bool(cell: &str) -> bool {
    let t = cell.trim();
    t.eq_ignore_ascii_case("true")
        || t.eq_ignore_ascii_case("false")
        || t.parse::<i64>().is_ok()
        || t.parse::<f64>().is_ok()
}

fn coerce_scalar(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Value::Null;
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Value::Number(Number::from(n));
    }
    if let Ok(f) = trimmed.parse::<f64>() {
        if let Some(num) = Number::from_f64(f) {
            return Value::Number(num);
        }
    }
    Value::String(trimmed.to_string())
}
