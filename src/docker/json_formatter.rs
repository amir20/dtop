use std::borrow::Cow;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};

use crate::core::theme::{self, LogColors};

/// Represents the type of a JSON value for efficient styling
#[derive(Clone, Debug)]
enum JsonValueType {
    String(String),
    Number(String),
    Bool(bool),
    Null,
    /// `{}` or `[]`
    Empty(&'static str),
}

impl JsonValueType {
    /// The value as span content, without copying it
    fn into_text(self) -> Cow<'static, str> {
        match self {
            JsonValueType::String(s) | JsonValueType::Number(s) => s.into(),
            JsonValueType::Bool(true) => "true".into(),
            JsonValueType::Bool(false) => "false".into(),
            JsonValueType::Null => "null".into(),
            JsonValueType::Empty(s) => s.into(),
        }
    }

    /// Get the string representation of the value
    fn as_str(&self) -> &str {
        match self {
            JsonValueType::String(s) | JsonValueType::Number(s) => s,
            JsonValueType::Bool(true) => "true",
            JsonValueType::Bool(false) => "false",
            JsonValueType::Null => "null",
            JsonValueType::Empty(s) => s,
        }
    }
}

/// Format JSON as colored ratatui Text with flattened key-value pairs
/// Returns Text with color-coded keys and values padded to multiples of 5 for alignment
pub fn format_json_as_text(json_value: &serde_json::Value) -> Text<'static> {
    // Flatten the JSON object into key-value pairs with type information
    let flattened = flatten_json("", json_value);

    let colors = theme::log_colors();

    // Create colored spans for each key=value pair
    let mut spans = Vec::new();

    for (key, value_type) in flattened {
        // Calculate padding to nearest multiple of 5, with at least 1 space
        // For example: length 13 -> pad to 15 (add 2 spaces)
        //              length 10 -> pad to 15 (add 5 spaces, not 0)
        let field_len = key.len() + 1 + value_type.as_str().len(); // +1 for "="
        let padding = 5 - field_len % 5;

        spans.push(Span::styled(
            key,
            Style::default()
                .fg(colors.json_key)
                .add_modifier(Modifier::BOLD),
        ));

        spans.push(Span::styled(
            "=",
            Style::default().fg(colors.json_punctuation),
        ));

        // Value color based on type (no parsing needed!)
        let value_style = get_value_style(&value_type, &colors);
        spans.push(Span::styled(value_type.into_text(), value_style));

        spans.push(Span::raw(&"     "[..padding]));
    }

    Text::from(Line::from(spans))
}

/// Determine the style for a value based on its type
fn get_value_style(value_type: &JsonValueType, colors: &LogColors) -> Style {
    match value_type {
        JsonValueType::Null | JsonValueType::Empty(_) => Style::default().fg(colors.json_null),
        JsonValueType::Bool(true) => Style::default().fg(colors.json_true),
        JsonValueType::Bool(false) => Style::default().fg(colors.json_false),
        JsonValueType::Number(_) => Style::default().fg(colors.json_number),
        JsonValueType::String(_) => Style::default().fg(colors.json_string),
    }
}

/// Shows line breaks and tabs inside a string as `\n`, `\r` and `\t`. A terminal
/// cell can't hold them, so ratatui would drop them and join the words around them.
fn escape_controls(s: &str) -> String {
    if s.contains(['\n', '\r', '\t']) {
        s.replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    } else {
        s.to_string()
    }
}

/// Recursively flatten a JSON value into dot-notation key-value pairs
/// Returns a vector of (key, value_type) tuples
fn flatten_json(prefix: &str, value: &serde_json::Value) -> Vec<(String, JsonValueType)> {
    let mut result = Vec::new();

    match value {
        serde_json::Value::Object(map) if map.is_empty() => {
            result.push((prefix.to_string(), JsonValueType::Empty("{}")));
        }
        serde_json::Value::Array(arr) if arr.is_empty() => {
            result.push((prefix.to_string(), JsonValueType::Empty("[]")));
        }
        serde_json::Value::Object(map) => {
            for (key, val) in map {
                let new_prefix = if prefix.is_empty() {
                    key.to_string()
                } else {
                    format!("{prefix}.{key}")
                };
                result.extend(flatten_json(&new_prefix, val));
            }
        }
        serde_json::Value::Array(arr) => {
            for (idx, val) in arr.iter().enumerate() {
                let new_prefix = format!("{prefix}[{idx}]");
                result.extend(flatten_json(&new_prefix, val));
            }
        }
        _ => {
            // Leaf value - capture type information
            let value_type = match value {
                serde_json::Value::String(s) => JsonValueType::String(escape_controls(s)),
                serde_json::Value::Number(n) => JsonValueType::Number(n.to_string()),
                serde_json::Value::Bool(b) => JsonValueType::Bool(*b),
                serde_json::Value::Null => JsonValueType::Null,
                _ => unreachable!(),
            };
            result.push((prefix.to_string(), value_type));
        }
    }

    result
}
