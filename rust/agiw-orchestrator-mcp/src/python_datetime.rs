// CPython 3.13, Lib/_pydatetime.py: def _ymd2ord(year, month, day)
fn ordinal(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let mut lengths = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
        lengths[1] = 29;
    }
    let index = (month - 1) as usize;
    if !(1..=lengths[index]).contains(&day) {
        return None;
    }
    let y = year - 1;
    let before = 365 * y + y / 4 - y / 100 + y / 400;
    Some(before + lengths[..index].iter().sum::<i64>() + day)
}

// CPython 3.13, Modules/_datetimemodule.c: parse_digits as used by datetime.fromisoformat
fn digits(text: &str) -> Option<i64> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

// CPython 3.13, Lib/_pydatetime.py: def fromisoformat(cls, date_string) for eci_fast_check.py: def timestamp(value)
pub fn fromisoformat(text: &str) -> Option<i64> {
    let (body, offset) = if let Some(body) = text.strip_suffix('Z') {
        (body, 0)
    } else {
        let (body, zone) = text.split_at_checked(text.len().checked_sub(6)?)?;
        let sign = match zone.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let minutes = digits(zone.get(1..3)?)? * 60 + digits(zone.get(4..)?)?;
        if zone.as_bytes()[3] != b':' || minutes >= 24 * 60 {
            return None;
        }
        (body, sign * minutes * 60)
    };
    let (stamp, fraction) = body.split_at_checked(19)?;
    let b = stamp.as_bytes();
    if [b[4], b[7], b[10], b[13], b[16]] != *b"--T::" {
        return None;
    }
    let days = ordinal(
        digits(stamp.get(..4)?)?,
        digits(stamp.get(5..7)?)?,
        digits(stamp.get(8..10)?)?,
    )? - 719_163;
    let hour = digits(stamp.get(11..13)?)?;
    let minute = digits(stamp.get(14..16)?)?;
    let second = digits(stamp.get(17..)?)?;
    if hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let micros = if fraction.is_empty() {
        0
    } else {
        let decimal = fraction.strip_prefix('.')?;
        if decimal.contains(['+', '-', 'Z']) {
            return None;
        }
        let keep = decimal.len().min(6);
        digits(decimal.get(..keep)?)? * 10_i64.pow(6 - keep as u32)
    };
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    Some(seconds * 1_000_000 + micros)
}
