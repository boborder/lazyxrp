//! Pure formatting helpers for XRPL amounts, paths, and time.

use serde_json::Value;

use super::types::{
    ArcValue, PathFindRow, PathFindSnapshot, RIPPLE_EPOCH_UNIX, RipplePathFindResult,
    asset_display_name,
};

/// Ripple epoch seconds (2000-01-01 UTC) → `YYYY-MM-DD HH:MM UTC`.
pub fn format_ripple_time_utc(seconds: u64) -> String {
    // Clamp the rare absurd-seconds case to 9999-12-31T23:59:59Z.
    let unix = RIPPLE_EPOCH_UNIX
        .saturating_add(seconds.min(i64::MAX as u64 - RIPPLE_EPOCH_UNIX as u64) as i64)
        .min(253_402_300_799);
    let (y, m, d) = civil_from_days(unix.div_euclid(86_400));
    let sod = unix.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {hh:02}:{mm:02} UTC",
        hh = sod / 3600,
        mm = sod % 3600 / 60
    )
}

/// Days since 1970-01-01 → proleptic Gregorian (year, month, day) (Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn xrp_to_drops(xrp: &str) -> color_eyre::Result<u64> {
    const DROPS_PER_XRP: u64 = 1_000_000;
    let overflow = || color_eyre::eyre::eyre!("XRP amount overflow");
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let bad = || color_eyre::eyre::eyre!("XRP amount must be digits with an optional fraction");
    if !xrp.split_once('.').map_or_else(
        || digits(xrp),
        |(w, f)| digits(w) && (f.is_empty() || digits(f)),
    ) {
        return Err(bad());
    }
    match xrp.split_once('.') {
        None => {
            let whole = xrp.parse::<u64>()?;
            whole.checked_mul(DROPS_PER_XRP).ok_or_else(overflow)
        }
        Some((whole, frac)) => {
            if frac.len() > 6 {
                return Err(color_eyre::eyre::eyre!(
                    "XRP amount can only have up to 6 decimal places"
                ));
            }
            let whole: u64 = whole.parse()?;
            let frac: u64 = format!("{frac:0<6}").parse()?;
            let whole_drops = whole.checked_mul(DROPS_PER_XRP).ok_or_else(overflow)?;
            whole_drops.checked_add(frac).ok_or_else(overflow)
        }
    }
}

pub fn drops_to_xrp(drops: &str) -> String {
    if let Ok(d) = drops.parse::<u128>() {
        return format!("{}.{:06}", d / 1_000_000, d % 1_000_000);
    }
    // Not a whole number of drops (e.g. fractional drops): best-effort float.
    let Ok(drops_num) = drops.parse::<f64>() else {
        return "-".to_string();
    };
    if !drops_num.is_finite() {
        return "-".to_string();
    }
    format!("{:.6}", drops_num / 1_000_000.0)
}

pub(crate) fn hex_to_ascii(hex: &str) -> Option<String> {
    hex::decode(hex)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

pub(crate) fn format_asset(v: Option<&Value>) -> String {
    match v {
        Some(Value::Object(m)) => m
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("XRP")
            .to_string(),
        _ => "XRP".to_string(),
    }
}

/// Amount field for path-find rows. Strings are XRP drops; objects are
/// `{currency, value}` where the currency label falls back to `fallback_label`
/// when missing.
pub fn format_path_amount(value: &Value, fallback_label: &str) -> String {
    match json_amount(value) {
        Some(JsonAmount::XrpDrops(drops)) => format!("{} XRP", drops_to_xrp(drops)),
        Some(JsonAmount::Issued {
            currency,
            value: amount,
            ..
        }) if currency.eq_ignore_ascii_case("XRP") => {
            // A real XRP amount is a drops string; if a malformed object says XRP, its `value`
            // is already in XRP units — dividing it by 1e6 would understate it a millionfold.
            format!("{amount} XRP")
        }
        Some(JsonAmount::Issued {
            currency,
            value: amount,
            ..
        }) => {
            format!("{amount} {}", asset_display_name(currency))
        }
        None if value.is_object() => {
            let obj = value.as_object().expect("checked is_object");
            let currency = obj
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or(fallback_label);
            let amount = obj.get("value").and_then(Value::as_str).unwrap_or("-");
            if currency.eq_ignore_ascii_case("XRP") {
                return format!("{amount} XRP");
            }
            format!("{amount} {}", asset_display_name(currency))
        }
        None => "-".to_string(),
    }
}

/// Short summary of the first computed path (currency/issuer hops).
pub fn summarize_paths_computed(paths_computed: &Value) -> String {
    let Some(paths) = paths_computed.as_array() else {
        return "-".into();
    };
    let Some(first_path) = paths.first().and_then(Value::as_array) else {
        return if paths.is_empty() {
            "-".into()
        } else {
            "direct".into()
        };
    };
    if first_path.is_empty() {
        return "direct".into();
    }
    let mut parts = Vec::with_capacity(first_path.len());
    for step in first_path {
        let step_label = path_step_label(step);
        if parts.last() != Some(&step_label) {
            parts.push(step_label);
        }
    }
    if parts.is_empty() {
        "-".into()
    } else {
        parts.join(" → ")
    }
}

fn path_step_label(step: &Value) -> String {
    if let Some(account) = step.as_str() {
        return shorten_r_address(account);
    }
    if let Some(account) = step.get("account").and_then(Value::as_str) {
        return shorten_r_address(account);
    }
    let currency = step.get("currency").and_then(Value::as_str).unwrap_or("?");
    if currency.eq_ignore_ascii_case("XRP") {
        return "XRP".into();
    }
    let asset_label = asset_display_name(currency);
    if let Some(issuer) = step.get("issuer").and_then(Value::as_str) {
        format!("{asset_label}@{}", shorten_r_address(issuer))
    } else {
        asset_label
    }
}

fn shorten_r_address(addr: &str) -> String {
    // Char-based: path steps are remote JSON strings and may contain multibyte characters.
    let n = addr.chars().count();
    if n > 10 {
        let head: String = addr.chars().take(4).collect();
        let tail: String = addr.chars().skip(n - 4).collect();
        format!("{head}…{tail}")
    } else {
        addr.to_string()
    }
}

pub fn path_hop_count(paths_computed: &Value) -> usize {
    paths_computed
        .as_array()
        .and_then(|paths| paths.first())
        .and_then(Value::as_array)
        .map_or(0, |p| p.len())
}

/// Human-readable hop count for the Path-Find table (`direct` / `1 hop` / `N hops`).
pub fn format_path_hops_label(hop_count: usize) -> String {
    match hop_count {
        0 => "direct".into(),
        1 => "1 hop".into(),
        n => format!("{n} hops"),
    }
}

fn source_amount_sort_key(value: &Value) -> f64 {
    // Non-finite values (e.g. remote "NaN") sort last, like unparsable ones.
    let parse = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite());
    value
        .as_str()
        .and_then(parse)
        .or_else(|| value.get("value").and_then(Value::as_str).and_then(parse))
        .unwrap_or(f64::MAX)
}

fn source_currency_group(value: &Value) -> (bool, &str, &str) {
    if value.is_string() {
        (false, "", "")
    } else {
        let currency = value.get("currency").and_then(Value::as_str).unwrap_or("");
        let issuer = value.get("issuer").and_then(Value::as_str).unwrap_or("");
        (true, currency, issuer)
    }
}

pub fn path_find_snapshot(result: &RipplePathFindResult, quote_label: &str) -> PathFindSnapshot {
    PathFindSnapshot {
        dest_summary: format_path_amount(&result.destination_amount, quote_label),
        rows: path_find_rows_from(result),
    }
}

pub fn path_find_rows_from(result: &RipplePathFindResult) -> Vec<PathFindRow> {
    let mut alternatives = result.alternatives.clone();
    alternatives.sort_by(|a, b| {
        source_currency_group(&a.source_amount)
            .cmp(&source_currency_group(&b.source_amount))
            .then_with(|| {
                source_amount_sort_key(&a.source_amount)
                    .total_cmp(&source_amount_sort_key(&b.source_amount))
            })
            .then_with(|| path_hop_count(&a.paths_computed).cmp(&path_hop_count(&b.paths_computed)))
    });
    alternatives
        .iter()
        .map(|alt| {
            let hops_n = path_hop_count(&alt.paths_computed);
            PathFindRow {
                send: format_path_amount(&alt.source_amount, "?"),
                hops: format_path_hops_label(hops_n),
                path: summarize_paths_computed(&alt.paths_computed),
                raw_json: ArcValue::new(serde_json::json!({
                    "source_amount": alt.source_amount,
                    "paths_computed": alt.paths_computed,
                })),
            }
        })
        .collect()
}

/// `ripple_path_find` `source_currencies` entry for a Payment quote.
/// The Send max field's currency prefix (`XRP`, `CUR:issuer[:value]`) wins; empty field
/// with an IOU Amount defaults to XRP. An XRP Amount needs a non-XRP source.
pub fn quote_source_currency(send_max_field: &str, amount_is_iou: bool) -> Result<Value, String> {
    let mut parts = send_max_field.trim().splitn(3, ':');
    let raw_currency = parts.next().unwrap_or_default().trim();
    let issuer = parts.next().map(str::trim).filter(|s| !s.is_empty());
    if raw_currency.is_empty() {
        return if amount_is_iou {
            Ok(serde_json::json!({"currency": "XRP"}))
        } else {
            Err("set Send max currency first (CUR:issuer), then quote".into())
        };
    }
    if raw_currency.eq_ignore_ascii_case("XRP") {
        return if amount_is_iou {
            Ok(serde_json::json!({"currency": "XRP"}))
        } else {
            Err("XRP→XRP needs no quote; set Send max to CUR:issuer".into())
        };
    }
    let Some(iss) = issuer else {
        return Err("Send max IOU source needs CUR:issuer".into());
    };
    let cur = super::util::iou_currency_from_input(raw_currency);
    Ok(serde_json::json!({"currency": cur, "issuer": iss}))
}

/// Cheapest `ripple_path_find` alternative in the requested source currency + `slippage_bps`
/// (rounded up) → Send max spec (`XRP:drops` / `CUR:issuer:value`). Alternatives in any other
/// currency/issuer are ignored: the node must not pick what the signer commits to.
pub fn send_max_spec_from_quote(
    result: &RipplePathFindResult,
    requested: &Value,
    slippage_bps: u32,
) -> Result<String, String> {
    let want_currency = requested
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("XRP");
    let want_issuer = requested.get("issuer").and_then(Value::as_str);
    let matches = |amount: &Value| match json_amount(amount) {
        Some(JsonAmount::XrpDrops(_)) => want_currency == "XRP",
        Some(JsonAmount::Issued {
            currency, issuer, ..
        }) => currency == want_currency && issuer.is_some() && issuer == want_issuer,
        None => false,
    };
    let best = result
        .alternatives
        .iter()
        .filter(|a| matches(&a.source_amount))
        .min_by(|a, b| {
            source_amount_sort_key(&a.source_amount)
                .total_cmp(&source_amount_sort_key(&b.source_amount))
        })
        .ok_or("no payment path found in the requested source currency")?;
    match json_amount(&best.source_amount) {
        Some(JsonAmount::XrpDrops(d)) => {
            let drops: u128 = d.parse().map_err(|_| format!("bad source drops: {d}"))?;
            let bps = u128::from(slippage_bps);
            drops
                .checked_mul(10_000 + bps)
                .map(|v| format!("XRP:{}", v.div_ceil(10_000)))
                .ok_or_else(|| format!("source drops out of range: {d}"))
        }
        Some(JsonAmount::Issued {
            currency,
            value,
            issuer: Some(issuer),
        }) => {
            let v: f64 = value
                .parse()
                .ok()
                .filter(|v: &f64| v.is_finite() && *v > 0.0)
                .ok_or_else(|| format!("bad source value: {value}"))?;
            let with_slip = v * (1.0 + f64::from(slippage_bps) / 10_000.0);
            if !with_slip.is_finite() {
                return Err(format!("source value out of range: {value}"));
            }
            // ponytail: round up at 6 significant digits in f64 (SendMax is a ceiling, so
            // slight over-allowance is safe); switch to decimal math if users need exact values.
            let decimals = (5 - with_slip.log10().floor() as i32).max(0);
            let scale = 10f64.powi(decimals);
            let rounded = ((with_slip * scale) - 1e-9).ceil() / scale;
            if !scale.is_finite() || !rounded.is_finite() {
                return Err(format!("source value out of range: {value}"));
            }
            let text = format!("{rounded:.*}", decimals as usize);
            let text = if text.contains('.') {
                text.trim_end_matches('0').trim_end_matches('.')
            } else {
                &text
            };
            Ok(format!("{currency}:{issuer}:{text}"))
        }
        _ => Err("unsupported source amount in path".into()),
    }
}
/// Decoded XRPL amount JSON: a string is XRP drops; an object with
/// `currency`+`value` is an issued-currency amount.
pub(crate) enum JsonAmount<'a> {
    XrpDrops(&'a str),
    Issued {
        currency: &'a str,
        value: &'a str,
        issuer: Option<&'a str>,
    },
}

/// Classify an XRPL amount JSON value (no allocation).
pub(crate) fn json_amount(value: &Value) -> Option<JsonAmount<'_>> {
    if let Some(s) = value.as_str() {
        return Some(JsonAmount::XrpDrops(s));
    }
    let obj = value.as_object()?;
    Some(JsonAmount::Issued {
        currency: obj.get("currency").and_then(Value::as_str)?,
        value: obj.get("value").and_then(Value::as_str)?,
        issuer: obj.get("issuer").and_then(Value::as_str),
    })
}

pub fn format_amount(value: Option<&Value>) -> String {
    match value {
        None => "-".to_string(),
        Some(v) => match json_amount(v) {
            Some(JsonAmount::XrpDrops(drops)) => drops_to_xrp(drops),
            Some(JsonAmount::Issued {
                currency,
                value: amount,
                ..
            }) => {
                format!("{amount} {currency}")
            }
            None => {
                let currency = v.get("currency").and_then(Value::as_str).unwrap_or("?");
                let amount = v.get("value").and_then(Value::as_str).unwrap_or("0");
                format!("{amount} {currency}")
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::PathAlternative;
    use super::*;
    use serde_json::json;

    /// TC-008-009: drops_to_xrp conversion; malformed input is unknown, never a false zero.
    /// `drops_to_xrp`: valid drops render with 6 decimals; invalid input yields "-".
    #[test]
    fn drops_to_xrp_converts() {
        assert_eq!(drops_to_xrp("1000000"), "1.000000");
        assert_eq!(drops_to_xrp("250000"), "0.250000");
        assert_eq!(drops_to_xrp("not-a-number"), "-");
        // Beyond 2^53 drops an f64 loses the last digits; whole-drop amounts stay exact.
        assert_eq!(
            drops_to_xrp("99999999999999999"),
            "99999999999.999999",
            "total-supply scale"
        );
    }

    /// Money invariant: every whole-drop amount survives drops → XRP string → drops
    /// (edges around 2^53 and the 10^17 XRP total supply included).
    #[test]
    fn drops_xrp_round_trip_is_lossless() {
        let edges = [
            0u64,
            1,
            999_999,
            1_000_000,
            (1 << 53) - 1,
            1 << 53,
            (1 << 53) + 1,
        ];
        let supply = 100_000_000_000_000_000u64;
        for d in edges.into_iter().chain([supply - 1, supply]) {
            assert_eq!(
                xrp_to_drops(&drops_to_xrp(&d.to_string())).unwrap(),
                d,
                "{d}"
            );
        }
    }

    /// TC-010-012: format_amount None / XRP drops / issued object
    /// `format_amount`: None → "-", XRP drops string → XRP amount, and an
    /// issued-currency object renders `value CUR`.
    #[test]
    fn format_amount_branches() {
        assert_eq!(format_amount(None), "-");

        let drops = json!("1000000");
        assert_eq!(format_amount(Some(&drops)), "1.000000");

        let issued = json!({"currency": "USD", "value": "1.5", "issuer": "rXyz"});
        assert_eq!(format_amount(Some(&issued)), "1.5 USD");
    }

    /// TC-139: `format_ripple_time_utc` — a known value renders correctly,
    /// epoch zero renders 2000-01-01, and u64::MAX clamps to 9999-12-31
    /// without panicking.
    #[test]
    fn format_ripple_time_utc_values() {
        // Ripple epoch 946684800 + 838204893 = unix 1784889693 → 2026-07-24 10:41 UTC
        assert_eq!(format_ripple_time_utc(838_204_893), "2026-07-24 10:41 UTC");
        assert_eq!(format_ripple_time_utc(0), "2000-01-01 00:00 UTC");
        assert_eq!(format_ripple_time_utc(59 * 86_400), "2000-02-29 00:00 UTC");
        // Leap-day boundary in 2024 (unix day 19_782 = ripple day 8_825).
        assert_eq!(
            format_ripple_time_utc(8_825 * 86_400),
            "2024-02-29 00:00 UTC"
        );
        assert_eq!(
            format_ripple_time_utc(8_826 * 86_400),
            "2024-03-01 00:00 UTC"
        );
        assert_eq!(format_ripple_time_utc(u64::MAX), "9999-12-31 23:59 UTC");
    }

    /// TC-141: xrp_to_drops — parses whole/fractional XRP into drops,
    /// accepts the u64::MAX boundary (18446744073709.551615 XRP), and
    /// rejects malformed or overflowing inputs.
    #[test]
    fn xrp_to_drops_converts_and_rejects_inputs() {
        let cases: [(&str, Option<u64>); 20] = [
            ("1", Some(1_000_000)),
            ("1.5", Some(1_500_000)),
            ("1.123456", Some(1_123_456)),
            ("0.000001", Some(1)),
            ("0", Some(0)),
            ("18446744073709.551615", Some(u64::MAX)),
            ("1.1234567", None),
            ("", None),
            ("abc", None),
            ("1.2.3", None),
            (".5", None),
            ("18446744073709.551616", None),
            ("18446744073710", None),
            // `u64::parse` accepts a leading `+`: "1.+5" must not become 1.05 XRP.
            ("+1", None),
            ("1.+5", None),
            ("+1.5", None),
            ("1.-5", None),
            ("1 .5", None),
            (" 1", None),
            ("1.5 ", None),
        ];
        for (input, expected) in cases {
            assert_eq!(xrp_to_drops(input).ok(), expected, "input: {input:?}");
        }
    }

    #[test]
    fn hex_to_ascii_cases() {
        let cases = [
            ("68656c6c6f", Some("hello".to_string())),
            ("", Some(String::new())),
            ("68656", None),
            ("zzzz", None),
            ("80", None),
        ];
        for (input, expected) in cases {
            assert_eq!(hex_to_ascii(input), expected, "input: {input:?}");
        }
    }

    /// TC-083: `summarize_paths_computed` — multi-hop currency chain,
    /// plain-account string steps, and hex currency decoded to display name.
    #[test]
    fn summarize_paths_computed_variants() {
        let paths = json!([[
            {"currency": "XRP", "type": 16},
            {"currency": "USD", "issuer": "rIssuer1", "type": 48},
            {"currency": "USD", "issuer": "rIssuer2", "type": 48}
        ]]);
        assert_eq!(
            summarize_paths_computed(&paths),
            "XRP → USD@rIssuer1 → USD@rIssuer2"
        );

        let string_step = json!([["rN7n67967NcFqXSBYfSouqMDPMaFmMgfe"]]);
        assert_eq!(summarize_paths_computed(&string_step), "rN7n…Mgfe");

        let hex_currency = json!([[
            {"currency": "524C555344000000000000000000000000000000", "issuer": "rIssuer1", "type": 48}
        ]]);
        assert_eq!(summarize_paths_computed(&hex_currency), "RLUSD@rIssuer1");
    }

    /// Remote multibyte strings must not panic the address shortener, and a
    /// NaN source amount must not break the sort order.
    #[test]
    fn remote_strings_do_not_panic_display_helpers() {
        let multibyte = format!("a{}", "é".repeat(12));
        assert_eq!(shorten_r_address(&multibyte), "aééé…éééé");

        assert_eq!(source_amount_sort_key(&json!("NaN")), f64::MAX);
        assert_eq!(source_amount_sort_key(&json!({"value": "inf"})), f64::MAX);
        assert_eq!(source_amount_sort_key(&json!("1.5")), 1.5);
    }

    #[test]
    fn format_path_amount_hex_currency() {
        let drops = json!("1000000");
        assert_eq!(format_path_amount(&drops, "?"), "1.000000 XRP");

        let amount = json!({
            "currency": "524C555344000000000000000000000000000000",
            "issuer": "rIssuer",
            "value": "1.05"
        });
        assert_eq!(format_path_amount(&amount, "?"), "1.05 RLUSD");
    }

    /// TC-084: path_find_rows_from — send/hops display rows, cheapest alternative first
    #[test]
    fn path_find_rows_rendering() {
        let direct = RipplePathFindResult {
            alternatives: vec![PathAlternative {
                paths_computed: json!([]),
                source_amount: json!("1000000"),
            }],
            destination_account: "rDest".into(),
            destination_amount: json!({"currency": "USD", "value": "1"}),
            source_account: "rSrc".into(),
        };
        let rows = path_find_rows_from(&direct);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].send, "1.000000 XRP");
        assert_eq!(rows[0].hops, "direct");

        let multi = RipplePathFindResult {
            alternatives: vec![
                PathAlternative {
                    paths_computed: json!([]),
                    source_amount: json!("2000000"),
                },
                PathAlternative {
                    paths_computed: json!([]),
                    source_amount: json!("1000000"),
                },
            ],
            destination_account: "rDest".into(),
            destination_amount: json!("1000000"),
            source_account: "rSrc".into(),
        };
        let rows = path_find_rows_from(&multi);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].send, "1.000000 XRP");
        assert_eq!(rows[1].send, "2.000000 XRP");
    }

    #[test]
    fn path_find_rows_groups_by_currency_and_sorts_numerically() {
        let alt = |source_amount: Value, hops: usize| PathAlternative {
            paths_computed: if hops == 0 {
                json!([])
            } else {
                json!([vec![json!({"currency": "USD"}); hops]])
            },
            source_amount,
        };
        let result = RipplePathFindResult {
            alternatives: vec![
                alt(json!({"currency": "USD", "issuer": "rB", "value": "5"}), 0),
                alt(json!("2000000"), 0),
                alt(
                    json!({"currency": "USD", "issuer": "rA", "value": "NaN"}),
                    0,
                ),
                alt(json!({"currency": "USD", "issuer": "rA", "value": "10"}), 0),
                alt(json!("1000000"), 2),
                alt(json!("1000000"), 1),
                alt(json!({"currency": "EUR", "issuer": "rA", "value": "3"}), 0),
                alt(json!({"currency": "USD", "issuer": "rA", "value": "2"}), 0),
            ],
            destination_account: "rDest".into(),
            destination_amount: json!({"currency": "USD", "value": "1"}),
            source_account: "rSrc".into(),
        };
        let rows = path_find_rows_from(&result);
        let summary: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r.send.as_str(), r.hops.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("1.000000 XRP", "1 hop"),
                ("1.000000 XRP", "2 hops"),
                ("2.000000 XRP", "direct"),
                ("3 EUR", "direct"),
                ("2 USD", "direct"),
                ("10 USD", "direct"),
                ("NaN USD", "direct"),
                ("5 USD", "direct"),
            ]
        );
    }

    /// TC-192: quote source currency — Send max prefix wins, IOU Amount defaults to XRP,
    /// XRP Amount needs a non-XRP prefix, IOU prefix needs an issuer.
    #[test]
    fn quote_source_currency_table() {
        let xrp = json!({"currency": "XRP"});
        let usd = json!({"currency": "USD", "issuer": "rI"});
        assert_eq!(quote_source_currency("", true).unwrap(), xrp);
        assert_eq!(quote_source_currency(" XRP ", true).unwrap(), xrp);
        assert_eq!(quote_source_currency("XRP:5", true).unwrap(), xrp);
        assert_eq!(quote_source_currency("usd:rI", false).unwrap(), usd);
        assert_eq!(quote_source_currency("USD:rI:3", false).unwrap(), usd);
        assert_eq!(
            quote_source_currency("RLUSD:rI", false).unwrap(),
            json!({"currency": "524C555344000000000000000000000000000000", "issuer": "rI"})
        );
        assert_eq!(
            quote_source_currency("Rlusd:rI", false).unwrap(),
            json!({"currency": "526C757364000000000000000000000000000000", "issuer": "rI"})
        );
        assert!(
            quote_source_currency("", false)
                .unwrap_err()
                .contains("Send max")
        );
        assert!(quote_source_currency("XRP", false).is_err());
        assert!(quote_source_currency("USD", true).is_err());
    }

    /// TC-206: Send max currency/issuer mismatch and slippage overflow → Err
    /// TC-193: quote → Send max spec — cheapest alternative, slippage rounds up, no path → Err.
    #[test]
    fn send_max_spec_from_quote_table() {
        let result = |sources: Vec<Value>| RipplePathFindResult {
            alternatives: sources
                .into_iter()
                .map(|source_amount| PathAlternative {
                    paths_computed: json!([]),
                    source_amount,
                })
                .collect(),
            destination_account: "rDest".into(),
            destination_amount: json!("1"),
            source_account: "rSrc".into(),
        };
        let xrp_req = json!({"currency": "XRP"});
        let usd_req = json!({"currency": "USD", "issuer": "rI"});
        let xrp = result(vec![json!("2000000"), json!("1000000")]);
        assert_eq!(
            send_max_spec_from_quote(&xrp, &xrp_req, 100).unwrap(),
            "XRP:1010000"
        );
        assert_eq!(
            send_max_spec_from_quote(&result(vec![json!("1")]), &xrp_req, 1).unwrap(),
            "XRP:2"
        );
        let iou = result(vec![
            json!({"currency": "USD", "issuer": "rI", "value": "10"}),
        ]);
        assert_eq!(
            send_max_spec_from_quote(&iou, &usd_req, 100).unwrap(),
            "USD:rI:10.1"
        );
        assert!(send_max_spec_from_quote(&result(vec![]), &xrp_req, 100).is_err());

        // Alternatives not matching the requested source are ignored, even when cheaper.
        let mixed = result(vec![
            json!({"currency": "EUR", "issuer": "rI", "value": "1"}),
            json!({"currency": "USD", "issuer": "rEvil", "value": "1"}),
            json!("5"),
            json!({"currency": "USD", "issuer": "rI", "value": "10"}),
        ]);
        assert_eq!(
            send_max_spec_from_quote(&mixed, &usd_req, 0).unwrap(),
            "USD:rI:10"
        );
        assert!(send_max_spec_from_quote(&iou, &xrp_req, 0).is_err());
        // Overflowing drops is an error, not a wrapped ceiling.
        let huge = result(vec![json!("340282366920938463463374607431768211455")]);
        assert!(send_max_spec_from_quote(&huge, &xrp_req, 100).is_err());
        // Extreme IOU values whose slippage or rounding scale overflows f64 → Err.
        let tiny_iou = result(vec![
            json!({"currency": "USD", "issuer": "rI", "value": "1e-308"}),
        ]);
        assert!(send_max_spec_from_quote(&tiny_iou, &usd_req, 100).is_err());
        let huge_iou = result(vec![
            json!({"currency": "USD", "issuer": "rI", "value": "1e308"}),
        ]);
        assert!(send_max_spec_from_quote(&huge_iou, &usd_req, 10_000).is_err());
    }
}
