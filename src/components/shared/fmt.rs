//! Display formatters: digit grouping, XRP formatting, text truncation, and local timestamps.

/// Thousands-separated decimal for an unsigned integer (single `String` allocation).
pub fn group_digits_u64(mut n: u64) -> String {
    if n == 0 {
        return String::from("0");
    }
    let mut buf = [0u8; 32];
    let mut i = buf.len();
    let mut group = 0u8;
    loop {
        if group == 3 {
            i -= 1;
            buf[i] = b',';
            group = 0;
        }
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        group += 1;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..])
        .expect("ledger/digits ASCII")
        .to_string()
}

/// Insert thousands separators into the integer part of a numeric string.
/// Preserves any decimal portion and a leading minus.
pub fn group_digits(s: &str) -> String {
    let (sign, rest) = match s.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", s),
    };
    let (int_part, frac_part) = match rest.find('.') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let bytes = int_part.as_bytes();
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(*b as char);
    }
    format!("{sign}{grouped}{frac_part}")
}

/// Format an XRP amount given as f64. Uses up to 6 decimals, trimming trailing zeros.
pub fn fmt_xrp(xrp: f64) -> String {
    let s = format!("{xrp:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    let final_str = if trimmed.is_empty() || trimmed == "-" || trimmed == "-0" {
        "0"
    } else {
        trimmed
    };
    group_digits(final_str)
}
/// Truncate long text with an ellipsis in the middle.
pub fn truncate_middle(s: &str, max_chars: usize) -> String {
    let char_count = s.chars().count();
    if max_chars <= 3 || char_count <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1) / 2;
    s.chars()
        .take(keep)
        .chain(['…'])
        .chain(s.chars().skip(char_count - keep))
        .collect()
}

/// Truncate `s` to at most `max_chars` characters, appending `…` when shortened.
pub fn truncate_end(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().nth(max_chars).is_none() {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Middle-ellipsis for long hex strings (e.g. validator pubkeys).
pub fn short_hex(hex: &str, head: usize, tail: usize) -> String {
    // Char-based: remote strings (e.g. dUNL keys) may contain multibyte characters.
    let n = hex.chars().count();
    if n <= head + tail + 1 {
        return hex.to_string();
    }
    let head_part: String = hex.chars().take(head).collect();
    let tail_part: String = hex.chars().skip(n - tail).collect();
    format!("{head_part}…{tail_part}")
}

#[cfg(unix)]
pub fn local_tm_from_secs(secs: i64) -> Option<libc::tm> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t_ts: libc::time_t = secs as libc::time_t;
    let result = unsafe { libc::localtime_r(&t_ts, &mut tm) };
    (!result.is_null()).then_some(tm)
}

#[cfg(windows)]
pub fn local_tm_from_secs(secs: i64) -> Option<libc::tm> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t_ts: libc::time_t = secs as libc::time_t;
    let err = unsafe { libc::localtime_s(&mut tm, &t_ts) };
    (err == 0).then_some(tm)
}

#[cfg(not(any(unix, windows)))]
pub fn local_tm_from_secs(_secs: i64) -> Option<libc::tm> {
    None
}

/// Format a unix timestamp as local-time `YYYY-MM-DD HH:MM:SS`.
pub fn fmt_local_datetime(secs: i64) -> String {
    let Some(tm) = local_tm_from_secs(secs) else {
        return "----/--/-- --:--:--".to_string();
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Format a `SystemTime` as local-time `HH:MM:SS`.
pub fn fmt_local_hms(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let Some(tm) = local_tm_from_secs(secs) else {
        return "--:--:--".to_string();
    };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Digit grouping and XRP formatting, including remote-supplied and tiny values.
    #[test]
    fn number_formatting() {
        // group digits inserts commas per thousands
        assert_eq!(group_digits("0"), "0");
        assert_eq!(group_digits("1234"), "1,234");
        assert_eq!(group_digits("1234567"), "1,234,567");
        assert_eq!(group_digits("123.45"), "123.45");
        assert_eq!(group_digits("1234567.890123"), "1,234,567.890123");
        assert_eq!(group_digits("-1234"), "-1,234");

        // fmt xrp trims trailing zeros and groups
        assert_eq!(fmt_xrp(0.0), "0");
        assert_eq!(fmt_xrp(1.5), "1.5");
        assert_eq!(fmt_xrp(55660.60415), "55,660.60415");
        assert_eq!(fmt_xrp(1_000_000.123456), "1,000,000.123456");

        // group digits u64 known values
        assert_eq!(group_digits_u64(0), "0");
        assert_eq!(group_digits_u64(1234), "1,234");
        assert_eq!(group_digits_u64(1_234_567), "1,234,567");
        assert_eq!(group_digits_u64(u64::MAX), "18,446,744,073,709,551,615");

        // fmt edge cases for remote and tiny values
        assert_eq!(short_hex("ééééééééééééééééééé", 3, 3), "ééé…ééé");
        assert_eq!(group_digits(""), "");
        assert_eq!(fmt_xrp(-0.0000001), "0");
    }

    /// Long keys and domains are shortened in the middle.
    #[test]
    fn text_truncation() {
        // short hex truncates long keys
        let key = "ED13AAFCB6A87BCB5D093C2EF37F04431C291126D674293305152D9776C6ABA4D6";
        assert_eq!(short_hex(key, 10, 8), "ED13AAFCB6…C6ABA4D6");
        assert_eq!(short_hex("abc", 10, 8), "abc");

        // truncate middle shortens long domain
        let s = "validator.xrpl-labs.example.com";
        assert_eq!(truncate_middle(s, 20), "validator…ample.com");
        assert_eq!(truncate_middle("short", 20), "short");
        assert_eq!(truncate_middle(s, 3), s); // max_chars <= 3 keeps original
        assert_eq!(truncate_middle("あいうえおかきくけこ", 7), "あいう…くけこ");

        // truncate end shortens with trailing ellipsis on char boundary
        assert_eq!(truncate_end("short", 10), "short");
        assert_eq!(truncate_end("exact", 5), "exact");
        assert_eq!(truncate_end("abcdef", 5), "abcd…");
        assert_eq!(truncate_end("あいうえお", 4), "あいう…");
        assert_eq!(truncate_end("abc", 1), "…");
        assert_eq!(truncate_end("abc", 0), "");
    }
}
