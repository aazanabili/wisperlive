//! On-disk serialization profile: Python `json.dump(indent=4,
//! ensure_ascii=False)` byte shape — 4-space indent, `": "` separators, raw
//! UTF-8 (no `\uXXXX` escapes), empty `{}`/`[]` inline, trailing `"\n"`.
//!
//! Structure is written here (with `serde_json` owning leaf escaping and
//! number rendering so `preserve_order`/numeric semantics stay untouched);
//! the platform line endings (CRLF on Windows / LF on POSIX — Python text
//! mode `newline=None` parity) are applied by the writer adapter (A6 §6).

use serde_json::{Map, Value};

use crate::config::document::{
    ConfigDocument, API_KEYS_PROTECTED, API_KEY_PLAINTEXT, API_KEY_PROTECTED_LEGACY,
};
use crate::config::managed::{default_config, is_managed, MANAGED_KEYS};
use crate::error::SerializeError;

const INDENT: &str = "    ";

/// Serialize a JSON value with the profile above. The result uses `\n` line
/// endings and no trailing newline — the disk wrapper adds one.
pub fn serialize_json(value: &Value) -> Result<String, SerializeError> {
    let mut buffer = String::new();
    write_value(&mut buffer, value, 0)?;
    Ok(buffer)
}

/// Disk layout (A3 §5.4): managed keys in `DEFAULT_CONFIG` order with
/// `api_key` removed → unknown keys in first-seen order → `api_key_protected`
/// appended LAST. Returns the exact logical file content, ending in `"\n"`
/// (the writer adapter converts line endings for the platform).
pub fn serialize_for_disk(
    view: &Map<String, Value>,
    document: &ConfigDocument,
    disk_keys: &Map<String, Value>,
    legacy_blob: Option<&Value>,
) -> Result<String, SerializeError> {
    let defaults = default_config();
    let mut output = Map::new();

    for key in MANAGED_KEYS {
        if key == API_KEY_PLAINTEXT {
            continue; // plaintext is never written to disk (K4/M12)
        }
        let value = if key == API_KEYS_PROTECTED {
            Value::Object(disk_keys.clone())
        } else {
            view.get(key)
                .or_else(|| defaults.get(key))
                .cloned()
                .unwrap_or(Value::Null)
        };
        output.insert(key.to_owned(), value);
    }

    for (key, value) in document.iter() {
        if is_managed(key) || key == API_KEY_PROTECTED_LEGACY {
            continue; // managed keys emit their normalized view value;
                      // the legacy envelope is appended last below
        }
        output.insert(key.clone(), value.clone());
    }

    if let Some(value) = legacy_blob {
        output.insert(API_KEY_PROTECTED_LEGACY.to_owned(), value.clone());
    }

    let mut text = serialize_json(&Value::Object(output))?;
    text.push('\n');
    Ok(text)
}

fn write_value(buffer: &mut String, value: &Value, depth: usize) -> Result<(), SerializeError> {
    match value {
        Value::Null => buffer.push_str("null"),
        Value::Bool(true) => buffer.push_str("true"),
        Value::Bool(false) => buffer.push_str("false"),
        Value::Number(_) | Value::String(_) => {
            // Leaf formatting (escapes, raw UTF-8, numeric rendering) is
            // delegated to serde_json's compact serializer so no behavior
            // drifts from the `preserve_order`/numeric contract.
            let leaf = serde_json::to_string(value)
                .map_err(|error| SerializeError::new(error.to_string()))?;
            buffer.push_str(&leaf);
        }
        Value::Array(items) => write_array(buffer, items, depth)?,
        Value::Object(map) => write_object(buffer, map, depth)?,
    }
    Ok(())
}

fn write_array(buffer: &mut String, items: &[Value], depth: usize) -> Result<(), SerializeError> {
    if items.is_empty() {
        buffer.push_str("[]");
        return Ok(());
    }
    buffer.push('[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            buffer.push(',');
        }
        push_newline_indent(buffer, depth + 1);
        write_value(buffer, item, depth + 1)?;
    }
    push_newline_indent(buffer, depth);
    buffer.push(']');
    Ok(())
}

fn write_object(
    buffer: &mut String,
    map: &Map<String, Value>,
    depth: usize,
) -> Result<(), SerializeError> {
    if map.is_empty() {
        buffer.push_str("{}");
        return Ok(());
    }
    buffer.push('{');
    for (index, (key, value)) in map.iter().enumerate() {
        if index > 0 {
            buffer.push(',');
        }
        push_newline_indent(buffer, depth + 1);
        let escaped_key = serde_json::to_string(&Value::String(key.clone()))
            .map_err(|error| SerializeError::new(error.to_string()))?;
        buffer.push_str(&escaped_key);
        buffer.push_str(": ");
        write_value(buffer, value, depth + 1)?;
    }
    push_newline_indent(buffer, depth);
    buffer.push('}');
    Ok(())
}

fn push_newline_indent(buffer: &mut String, depth: usize) {
    buffer.push('\n');
    for _ in 0..depth {
        buffer.push_str(INDENT);
    }
}
