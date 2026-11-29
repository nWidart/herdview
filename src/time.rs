//! Timestamp parsing without a date library: ISO 8601 from ai-ledger,
//! and the `ctime`-style `procStart` in Claude Code session files.

/// Days from 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds since the Unix epoch for a UTC civil time, after a range check.
fn epoch_secs(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)` into seconds since the Unix
/// epoch. Fractional seconds are dropped.
pub fn parse_iso8601(text: &str) -> Option<u64> {
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, min, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);

    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        rest = &fraction[digits..];
    }
    let offset = match rest.as_bytes() {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let digit = |b: &u8| b.is_ascii_digit().then(|| i64::from(b - b'0'));
            let minutes = (digit(h1)? * 10 + digit(h2)?) * 60 + digit(m1)? * 10 + digit(m2)?;
            if *sign == b'+' {
                minutes * 60
            } else {
                -minutes * 60
            }
        }
        _ => return None,
    };
    u64::try_from(epoch_secs(year, month, day, hour, min, sec)? - offset).ok()
}

/// Parses a `ctime`-style UTC time, `Sun Nov 29 09:30:45 2026`, into seconds
/// since the Unix epoch. Claude Code writes `procStart` in this form, in UTC:
/// it is the process start time that `ps -o lstart` prints, less the local
/// offset.
pub fn parse_ctime_utc(text: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let [_weekday, month, day, clock, year] = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .try_into()
        .ok()?;
    let month = MONTHS.iter().position(|m| *m == month)? as i64 + 1;
    let mut clock = clock.split(':').map(|part| part.parse::<i64>().ok());
    let (Some(Some(hour)), Some(Some(min)), Some(Some(sec)), None) =
        (clock.next(), clock.next(), clock.next(), clock.next())
    else {
        return None;
    };
    let secs = epoch_secs(year.parse().ok()?, month, day.parse().ok()?, hour, min, sec)?;
    u64::try_from(secs).ok()
}

/// The wall clock as `HH:MM:SS`, in local time where the platform says.
pub fn clock(epoch_secs: u64) -> String {
    #[cfg(unix)]
    {
        let secs = epoch_secs as libc::time_t;
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: both pointers are valid; localtime_r fills `tm` on success.
        if !unsafe { libc::localtime_r(&secs, tm.as_mut_ptr()) }.is_null() {
            // SAFETY: localtime_r returned non-null, so `tm` is initialized.
            let tm = unsafe { tm.assume_init() };
            return format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec);
        }
    }
    let day = epoch_secs % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3_600, day / 60 % 60, day % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iso_timestamps() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso8601("2026-11-29T08:54:22.070Z"),
            Some(1_795_942_462)
        );
        assert_eq!(parse_iso8601("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(
            parse_iso8601("2026-11-29T10:54:22+02:00"),
            parse_iso8601("2026-11-29T08:54:22Z")
        );
    }

    #[test]
    fn rejects_malformed_iso() {
        for text in [
            "",
            "2026-11-29",
            "2026-13-01T00:00:00Z",
            "2026-11-29T08:54:22",
            "x026-11-29T08:54:22Z",
        ] {
            assert_eq!(parse_iso8601(text), None, "{text}");
        }
    }

    #[test]
    fn parses_proc_start() {
        // Seen on a live session file: startedAt 1795945353536 ms.
        assert_eq!(
            parse_ctime_utc("Sun Nov 29 09:42:33 2026"),
            Some(1_795_945_353)
        );
        // A space-padded day, as ctime writes it.
        assert_eq!(
            parse_ctime_utc("Mon Nov  2 00:00:00 2026"),
            parse_iso8601("2026-11-02T00:00:00Z")
        );
        for text in [
            "",
            "Sun Nov 29 09:42:33",
            "Sun Foo 29 09:42:33 2026",
            "Sun Nov 29 09:42 2026",
            "Sun Nov 29 25:00:00 2026",
            "Sun Nov 29 09:42:33:01 2026",
        ] {
            assert_eq!(parse_ctime_utc(text), None, "{text}");
        }
    }
}
