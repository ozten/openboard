//! RFC 3339 timestamps without a date-time dependency.

use std::time::{SystemTime, UNIX_EPOCH};

/// The current time as an RFC 3339 UTC timestamp with millisecond precision.
pub(crate) fn now_rfc3339() -> String {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_rfc3339(since_epoch.as_secs() as i64, since_epoch.subsec_millis())
}

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> i64 {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX)
}

/// Formats milliseconds since the Unix epoch like [`now_rfc3339`].
pub(crate) fn rfc3339_from_ms(ms: i64) -> String {
    format_rfc3339(ms.div_euclid(1000), ms.rem_euclid(1000) as u32)
}

/// Days since the epoch, after Howard Hinnant's public domain algorithm.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Why [`ms_from_when`] refused a `not_before`, to follow its name.
pub(crate) type BadWhen = &'static str;

const NOT_A_WHEN: BadWhen = "is not an RFC 3339 time or a duration";
const TOO_FAR: BadWhen = "is more than 3650 days ahead";

/// Reads a `not_before` as a caller writes it: a duration from `now` such as
/// `30m`, or an RFC 3339 time with `Z` or an offset. A time before the epoch
/// reads as the epoch.
pub(crate) fn ms_from_when(text: &str, now: i64) -> Result<i64, BadWhen> {
    let ahead = openboard_api::tasks::MAX_NOT_BEFORE_DAYS as i64 * 86_400_000;
    if text.len() > 64 || !text.is_ascii() || text.is_empty() {
        return Err(NOT_A_WHEN);
    }
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if digits(text) {
        return Err("is a bare number: a duration needs s, m, h or d");
    }
    let (count, unit) = text.split_at(text.len() - 1);
    let unit_ms: Option<i64> = match unit {
        "s" => Some(1_000),
        "m" => Some(60_000),
        "h" => Some(3_600_000),
        "d" => Some(86_400_000),
        _ => None,
    };
    if let Some(unit_ms) = unit_ms.filter(|_| digits(count)) {
        return count
            .parse::<i64>()
            .ok()
            .and_then(|count| count.checked_mul(unit_ms))
            .filter(|ms| *ms <= ahead)
            .and_then(|ms| now.checked_add(ms))
            .ok_or(TOO_FAR);
    }
    let ms = ms_from_offset_time(text)?;
    if ms > now.saturating_add(ahead) {
        return Err(TOO_FAR);
    }
    Ok(ms.max(0))
}

fn ms_from_offset_time(text: &str) -> Result<i64, BadWhen> {
    let bytes = text.as_bytes();
    let shaped = |part: &[u8], shape: &str| {
        part.len() == shape.len()
            && part.iter().zip(shape.bytes()).all(|(b, s)| match s {
                b'0' => b.is_ascii_digit(),
                b'T' => matches!(b, b'T' | b't'),
                _ => *b == s,
            })
    };
    let number = |part: &[u8]| part.iter().fold(0, |n, b| n * 10 + i64::from(b - b'0'));
    let Some((clock, mut rest)) = bytes.split_at_checked(19) else {
        return Err(NOT_A_WHEN);
    };
    if !shaped(clock, "0000-00-00T00:00:00") {
        return Err(NOT_A_WHEN);
    }
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix(b".") {
        let length = fraction.iter().take_while(|b| b.is_ascii_digit()).count();
        if length == 0 {
            return Err(NOT_A_WHEN);
        }
        millis = (0..3).fold(0, |n, i| {
            let digit = fraction.get(i).filter(|_| i < length);
            n * 10 + digit.map_or(0, |b| i64::from(b - b'0'))
        });
        rest = &fraction[length..];
    }
    let offset_minutes = match rest {
        b"Z" | b"z" => 0,
        [] => return Err("is a time without `Z` or an offset"),
        [sign @ (b'+' | b'-'), offset @ ..] if shaped(offset, "00:00") => {
            let (hours, minutes) = (number(&offset[..2]), number(&offset[3..]));
            if hours > 23 || minutes > 59 {
                return Err("has an impossible offset");
            }
            let total = hours * 60 + minutes;
            if *sign == b'-' {
                -total
            } else {
                total
            }
        }
        _ => return Err(NOT_A_WHEN),
    };
    let (year, month, day) = (
        number(&clock[..4]),
        number(&clock[5..7]),
        number(&clock[8..10]),
    );
    let (hour, minute, second) = (
        number(&clock[11..13]),
        number(&clock[14..16]),
        number(&clock[17..]),
    );
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if day < 1 || day > month_days || hour > 23 || minute > 59 || second > 59 {
        return Err("is an impossible date or time");
    }
    let secs = days_from_civil(year, month, day) * 86_400
        + hour * 3_600
        + (minute - offset_minutes) * 60
        + second;
    Ok(secs * 1_000 + millis)
}

/// Reads a time written as [`rfc3339_from_ms`] writes it, and no other.
pub(crate) fn ms_from_rfc3339(text: &str) -> Option<i64> {
    let field = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (field(0, 4)?, field(5, 7)?, field(8, 10)?);
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + field(11, 13)? * 3_600 + field(14, 16)? * 60 + field(17, 19)?;
    let ms = secs * 1_000 + field(20, 23)?;
    (rfc3339_from_ms(ms) == text).then_some(ms)
}

/// Formats seconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub(crate) fn format_rfc3339(secs: i64, millis: u32) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days, after Howard Hinnant's public domain algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_written_time_reads_back_to_the_millisecond() {
        for ms in [0, 1, 999, 951_825_600_000, 1_798_675_199_999] {
            assert_eq!(
                super::ms_from_rfc3339(&super::rfc3339_from_ms(ms)),
                Some(ms)
            );
        }
        for text in [
            "",
            "tomorrow",
            "2027-01-06T00:00:00Z",
            "2027-02-30T00:00:00.000Z",
            "2027-01-06T00:00:00.000+00:00",
            "2027-01-+6T00:00:00.000Z",
        ] {
            assert_eq!(super::ms_from_rfc3339(text), None, "{text}");
        }
    }

    #[test]
    fn a_when_is_a_duration_or_a_time_with_an_offset() {
        use super::ms_from_when;
        // 2027-01-06T00:00:00Z
        let now = 1_799_193_600_000;
        let read = |text: &str| ms_from_when(text, now);
        assert_eq!(read("0s"), Ok(now));
        assert_eq!(read("90s"), Ok(now + 90_000));
        assert_eq!(read("30m"), Ok(now + 1_800_000));
        assert_eq!(read("2h"), Ok(now + 7_200_000));
        assert_eq!(read("3650d"), Ok(now + 3650 * 86_400_000));
        for same in [
            "2027-01-06T00:00:00Z",
            "2027-01-06t00:00:00z",
            "2027-01-06T00:00:00.000+00:00",
            "2027-01-06T05:45:00+05:45",
            "2027-01-05T23:00:00-01:00",
        ] {
            assert_eq!(read(same), Ok(now), "{same}");
        }
        assert_eq!(read("2027-01-06T00:00:00.5Z"), Ok(now + 500));
        assert_eq!(read("2027-01-06T00:00:00.123456789012Z"), Ok(now + 123));
        assert_eq!(read("2028-02-29T00:00:00Z").map(|ms| ms > now), Ok(true));
        assert_eq!(read("2001-01-01T00:00:00Z"), Ok(978_307_200_000));
        assert_eq!(read("0000-01-01T00:00:00+23:59"), Ok(0));
        for bad in [
            "",
            "30",
            "m",
            "30M",
            "1.5h",
            "-5m",
            "+5m",
            "5 m",
            " 5m",
            "1w",
            "1h30m",
            "3651d",
            "99999999999999999999s",
            "9223372036854775807d",
            "tomorrow",
            "2027-01-06",
            "2027-01-06T00:00:00",
            "2027-01-06T00:00:00.Z",
            "2027-01-06 00:00:00Z",
            "2027-01-06T00:00Z",
            "2027-01-06T00:00:00+0100",
            "2027-01-06T00:00:00+24:00",
            "2027-01-06T00:00:00+00:60",
            "2027-01-06T00:00:00Zx",
            "2027-02-29T00:00:00Z",
            "2027-04-31T00:00:00Z",
            "2027-13-01T00:00:00Z",
            "2027-00-01T00:00:00Z",
            "2027-01-00T00:00:00Z",
            "2027-01-06T24:00:00Z",
            "2027-01-06T00:60:00Z",
            "2027-01-06T00:00:60Z",
            "9999-12-31T23:59:59Z",
            "5\u{e9}",
            "\u{e9}",
            "2027-01-06T00:00:0\u{e9}Z",
            "\u{ff13}\u{ff10}m",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
        assert!(read(&"1".repeat(10_000)).is_err());
    }

    use super::format_rfc3339;

    #[test]
    fn formats_known_instants() {
        assert_eq!(format_rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_rfc3339(951_782_400, 7), "2000-02-29T00:00:00.007Z");
        assert_eq!(
            format_rfc3339(1_794_960_000 + 86_399, 999),
            "2026-11-18T23:59:59.999Z"
        );
    }
}
