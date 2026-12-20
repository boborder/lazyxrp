use crate::components::shared::{fmt, theme};
use crate::xrpl::{JsonAmount, drops_to_xrp, hex_to_ascii, json_amount};
use ratatui::text::{Line, Span};
use serde_json::Value;
use std::borrow::Cow;

/// `label: value`, both in the accent style.
pub(crate) fn detail_line(label: impl Into<Cow<'static, str>>, value: String) -> Line<'static> {
    let accent = theme::accent_style();
    Line::from(vec![
        Span::styled(label, accent),
        Span::raw(": "),
        Span::styled(value, accent),
    ])
}

/// Push Account, Sequence, Fee directly from a serde_json::Value without cloning.
pub(crate) fn push_common_lines_from_value(lines: &mut Vec<Line>, tx: &Value) {
    if let Some(account) = tx.get("Account").and_then(Value::as_str) {
        lines.push(detail_line("Account", account.to_string()));
    }
    if let Some(seq) = tx.get("Sequence").and_then(Value::as_u64) {
        lines.push(detail_line("Sequence", seq.to_string()));
    }
    if let Some(fee) = tx.get("Fee").and_then(Value::as_str) {
        lines.push(Line::from(vec![
            Span::styled("Fee", theme::accent_style()),
            Span::raw(": "),
            Span::styled(drops_to_xrp(fee), theme::dim_style()),
        ]));
    }
}

/// Format a transaction Amount field directly from serde_json::Value (no clone).
pub(crate) fn format_xrpl_amount_from_value(value: &Value) -> String {
    match json_amount(value) {
        Some(JsonAmount::XrpDrops(s)) => drops_to_xrp(s),
        Some(JsonAmount::Issued {
            currency,
            value: amount,
            issuer,
        }) => match issuer {
            Some(issuer) => format!("{amount} {currency} (issuer: {issuer})"),
            None => format!("{amount} {currency}"),
        },
        None => value
            .as_u64()
            .map_or_else(|| value.to_string(), |n| drops_to_xrp(&n.to_string())),
    }
}

fn is_amount_field(key: &str) -> bool {
    // MPT counts are plain integers in token units, not drops.
    const MPT_UNITS: [&str; 4] = [
        "MaximumAmount",
        "OutstandingAmount",
        "MPTAmount",
        "LockedAmount",
    ];
    matches!(
        key,
        "Fee"
            | "SendMax"
            | "DeliverMin"
            | "Balance"
            | "TakerGets"
            | "TakerPays"
            | "delivered_amount"
    ) || (key.ends_with("Amount") && !MPT_UNITS.contains(&key))
}

pub(crate) fn format_value(key: &str, value: &Value) -> String {
    if is_amount_field(key) {
        if let Some(s) = value.as_str()
            && s.parse::<u64>().is_err()
        {
            return s.to_string();
        }
        if value.as_str().is_some() || value.as_u64().is_some() {
            return format!("{} XRP", format_xrpl_amount_from_value(value));
        }
        if value.is_object() {
            return format_xrpl_amount_from_value(value);
        }
    }

    match value {
        Value::String(s) => {
            if key == "Domain" {
                return hex_to_ascii(s).unwrap_or_else(|| s.clone());
            }
            s.clone()
        }
        Value::Object(_) => {
            if json_amount(value).is_some() {
                return format_xrpl_amount_from_value(value);
            }
            fmt::truncate_end(&value.to_string(), 81)
        }
        Value::Array(arr) => format!("[{} items]", arr.len()),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Account-only TX renders one Account line; all-field TX renders 3 lines.
    #[test]
    fn push_common_lines_from_value_all_fields() {
        let cases: [(&str, Value, usize, [&str; 3]); 2] = [
            (
                "account_only",
                json!({"Account":"rTest"}),
                1,
                ["rTest", "", ""],
            ),
            (
                "all_fields",
                json!({"Account":"rTest","Sequence":42,"Fee":"1000"}),
                3,
                ["rTest", "42", "0.001000"],
            ),
        ];
        for (_name, tx, count, expect) in cases {
            let mut lines = Vec::new();
            push_common_lines_from_value(&mut lines, &tx);
            assert_eq!(lines.len(), count);
            for (i, needle) in expect.iter().enumerate() {
                if needle.is_empty() {
                    break;
                }
                assert!(lines[i].to_string().contains(needle));
            }
        }
    }

    #[test]
    fn format_value_maps_json_fields_to_display_strings() {
        let cases = [
            ("Amount", json!("1000000"), "1.000000 XRP"),
            ("Amount", json!(1_000_000), "1.000000 XRP"),
            ("Amount", json!("not_a_number"), "not_a_number"),
            (
                "Amount",
                json!({"value":"100","currency":"USD","issuer":"rsA2LpG"}),
                "100 USD (issuer: rsA2LpG)",
            ),
            (
                "LimitAmount",
                json!({"currency":"EUR","value":"50"}),
                "50 EUR",
            ),
            (
                "LimitAmount",
                json!({"currency":"EUR","value":"50","issuer":"rsA2LpG"}),
                "50 EUR (issuer: rsA2LpG)",
            ),
            ("delivered_amount", json!("2500000"), "2.500000 XRP"),
            ("MaximumAmount", json!("1000"), "1000"),
            ("OutstandingAmount", json!("1000"), "1000"),
            ("MPTAmount", json!("7"), "7"),
            ("Domain", json!("6578616d706c652e636f6d"), "example.com"),
            ("Domain", json!("zzzz"), "zzzz"),
            ("Memo", json!("hello"), "hello"),
            ("Memos", json!([1, 2, 3]), "[3 items]"),
            ("Count", json!(42), "42"),
            ("Nothing", json!(null), "null"),
        ];
        for (key, value, expected) in cases {
            assert_eq!(format_value(key, &value), expected, "key={key}");
        }
    }

    /// TC-152: long objects truncate to 80 chars + `…` on a char boundary; short pass through.
    #[test]
    fn format_value_long_object_truncates_on_char_boundary() {
        let v = json!({"a":"x".repeat(100)});
        let full = v.to_string();
        let prefix: String = full.chars().take(80).collect();
        assert_eq!(format_value("Foo", &v), format!("{prefix}…"));

        // Multibyte field values must not panic when the 80-char cut lands mid-codepoint.
        let v = json!({"note":"あ".repeat(90)});
        let result = format_value("Foo", &v);
        assert!(result.ends_with('…'));
        assert_eq!(result.chars().count(), 81, "80 chars + ellipsis");
        assert!(result.contains('あ'));

        let short = json!({"a":"accent"});
        assert_eq!(format_value("Foo", &short), short.to_string());
    }
}
