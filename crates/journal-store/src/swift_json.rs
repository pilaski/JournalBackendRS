//! JSON the way the Swift implementation writes it.
//!
//! Some JSON files live *inside* a journal folder (`.journal.json`,
//! `.repository.json`) and are read and written by both the Swift apps and
//! this crate, often through a sync service. Writing them in exactly the same
//! shape keeps a file from flip-flopping between two spellings on every save,
//! which a sync service would see as a change each time.
//!
//! Foundation's `JSONEncoder` with `[.prettyPrinted, .sortedKeys]` writes:
//!
//! - two-space indentation,
//! - `"key" : value` (a space on both sides of the colon),
//! - keys sorted by their UTF-8 bytes,
//! - `/` escaped as `\/`,
//! - empty containers as `{}` and `[]`.
//!
//! [`to_pretty_sorted`] reproduces that. Reading needs nothing special:
//! any JSON parser accepts both spellings.
//!
//! The module also holds the serde shapes Swift's synthesised `Codable` uses
//! for values that Rust would naturally write differently: `Date` as seconds
//! since 2001-01-01, and `Data` as base64.

use serde::Serialize;
use serde_json::Value;

/// Serialises `value` as Foundation's pretty-printed, sorted-keys JSON.
pub fn to_pretty_sorted<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<Vec<u8>> {
    let tree = serde_json::to_value(value)?;
    let mut out = String::new();
    write_value(&tree, 0, &mut out);
    Ok(out.into_bytes())
}

/// Serialises a JSON tree as Foundation's pretty-printed, sorted-keys JSON.
pub fn value_to_pretty_sorted(value: &Value) -> Vec<u8> {
    let mut out = String::new();
    write_value(value, 0, &mut out);
    out.into_bytes()
}

fn write_value(value: &Value, depth: usize, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                indent(depth + 1, out);
                write_value(item, depth + 1, out);
                if index + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            indent(depth, out);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
            out.push_str("{\n");
            for (index, key) in keys.iter().enumerate() {
                indent(depth + 1, out);
                write_string(key, out);
                out.push_str(" : ");
                write_value(&map[*key], depth + 1, out);
                if index + 1 < keys.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            indent(depth, out);
            out.push('}');
        }
    }
}

fn indent(depth: usize, out: &mut String) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Serde shape of Swift's default `Date` encoding: a floating-point number of
/// seconds since 2001-01-01 00:00:00 UTC (the "reference date").
pub mod reference_date {
    use chrono::{DateTime, TimeZone, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    /// Seconds between the Unix epoch and the reference date.
    pub const OFFSET: f64 = 978_307_200.0;

    /// The instant as seconds since the reference date.
    pub fn to_seconds(date: &DateTime<Utc>) -> f64 {
        date.timestamp_millis() as f64 / 1000.0 - OFFSET
    }

    /// The instant `seconds` after the reference date.
    pub fn from_seconds(seconds: f64) -> DateTime<Utc> {
        let millis = ((seconds + OFFSET) * 1000.0).round() as i64;
        Utc.timestamp_millis_opt(millis).single().unwrap_or_default()
    }

    /// Serialises a date.
    pub fn serialize<S: Serializer>(date: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(to_seconds(date))
    }

    /// Deserialises a date.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        f64::deserialize(d).map(from_seconds)
    }

    /// The same, for an optional date.
    pub mod option {
        use super::*;
        use serde::Serialize;

        /// Serialises an optional date.
        pub fn serialize<S: Serializer>(date: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
            date.as_ref().map(to_seconds).serialize(s)
        }

        /// Deserialises an optional date.
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
            Ok(Option::<f64>::deserialize(d)?.map(from_seconds))
        }
    }
}

/// Serde shape of Swift's default `Data` encoding: a base64 string.
pub mod base64_data {
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    /// Serialises bytes as base64.
    pub fn serialize<S: Serializer>(data: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(data))
    }

    /// Deserialises base64 into bytes.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(text).map_err(serde::de::Error::custom)
    }

    /// The same, for optional bytes.
    pub mod option {
        use super::*;
        use serde::Serialize;

        /// Serialises optional bytes.
        pub fn serialize<S: Serializer>(data: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
            data.as_ref().map(|d| base64::engine::general_purpose::STANDARD.encode(d)).serialize(s)
        }

        /// Deserialises optional bytes.
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
            match Option::<String>::deserialize(d)? {
                Some(text) => base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .map(Some)
                    .map_err(serde::de::Error::custom),
                None => Ok(None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_foundation_style() {
        let value = serde_json::json!({"b": [1, {}], "a": "x/y", "c": []});
        let text = String::from_utf8(value_to_pretty_sorted(&value)).unwrap();
        assert_eq!(text, "{\n  \"a\" : \"x\\/y\",\n  \"b\" : [\n    1,\n    {}\n  ],\n  \"c\" : []\n}");
    }

    #[test]
    fn reference_dates_round_trip() {
        let date = reference_date::from_seconds(0.0);
        assert_eq!(date.to_rfc3339(), "2001-01-01T00:00:00+00:00");
        assert_eq!(reference_date::to_seconds(&date), 0.0);
    }
}
