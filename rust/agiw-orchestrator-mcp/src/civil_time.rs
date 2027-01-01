use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub weekday: u32,
}

// Howard Hinnant, chrono-Compatible Low-Level Date Algorithms: civil_from_days(Int z)
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

// Howard Hinnant, chrono-Compatible Low-Level Date Algorithms: weekday_from_days(Int z)
pub fn weekday_from_days(days: i64) -> u32 {
    (days + 4).rem_euclid(7) as u32
}

// CPython 3.13, Lib/datetime.py: def _fromtimestamp(cls, t, utc, tz)
pub fn from_unix_seconds(seconds: i64) -> Civil {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    Civil {
        year,
        month,
        day,
        hour: rest / 3600,
        minute: rest / 60 % 60,
        second: rest % 60,
        weekday: weekday_from_days(days),
    }
}

// CPython 3.13, Lib/datetime.py: def now(cls, tz=None)
pub fn now() -> Civil {
    at(SystemTime::now())
}

// CPython 3.13, Lib/datetime.py: def _fromtimestamp(cls, t, utc, tz)
pub fn at(time: SystemTime) -> Civil {
    let seconds = unix_nanos(time) as f64 / 1_000_000_000.0;
    let micros = (seconds.fract() * 1_000_000.0).round_ties_even() as i64;
    from_unix_seconds((seconds as i64).saturating_add(micros.div_euclid(1_000_000)))
}

// CPython 3.13, Modules/timemodule.c: time_time_ns
pub fn unix_nanos(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(delta) => delta.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    }
}

impl Civil {
    // CPython 3.13, Modules/_datetimemodule.c: static PyObject *datetime_strftime(PyDateTime_DateTime *self, PyObject *args, PyObject *kw) with "%Y%m%dT%H%M%SZ"
    pub fn stamp(&self) -> String {
        format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    // CPython 3.13, Modules/_datetimemodule.c: static PyObject *datetime_isoformat(PyDateTime_DateTime *self, PyObject *args, PyObject *kw)
    pub fn iso(&self) -> String {
        format!(
            "{}T{:02}:{:02}:{:02}Z",
            self.day_text(),
            self.hour,
            self.minute,
            self.second
        )
    }

    // CPython 3.13, Modules/_datetimemodule.c: static PyObject *datetime_strftime(PyDateTime_DateTime *self, PyObject *args, PyObject *kw) with "%Y-%m-%d"
    pub fn day_text(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    // RFC 9110, Section 5.6.7: IMF-fixdate
    pub fn imf_fixdate(&self) -> String {
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
            DAYS[self.weekday as usize],
            self.day,
            MONTHS[self.month as usize - 1],
            self.year,
            self.hour,
            self.minute,
            self.second
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_instants() {
        let epoch = from_unix_seconds(0);
        assert_eq!(epoch.iso(), "1970-01-01T00:00:00Z");
        assert_eq!(
            from_unix_seconds(784_111_777).imf_fixdate(),
            "Sun, 06 Nov 1994 08:49:37 GMT"
        );
        assert_eq!(from_unix_seconds(951_782_400).day_text(), "2000-02-29");
        assert_eq!(from_unix_seconds(1_797_249_131).stamp(), "20261214T115211Z");
    }

    #[test]
    fn days_are_contiguous() {
        let mut previous = civil_from_days(-800_000);
        for days in -799_999..800_000 {
            let current = civil_from_days(days);
            let next_day =
                current.2 == previous.2 + 1 && current.1 == previous.1 && current.0 == previous.0;
            let next_month = current.2 == 1
                && (current.1 == previous.1 + 1 || (current.1 == 1 && previous.1 == 12));
            assert!(next_day || next_month, "{days}");
            previous = current;
        }
    }
}

// Optional Kani harness. CI does not run Kani.
#[cfg(kani)]
mod verification {
    use super::*;

    #[kani::proof]
    fn civil_from_days_is_in_range() {
        let days: i64 = kani::any();
        kani::assume((-1_000_000_000..1_000_000_000).contains(&days));
        let (_, month, day) = civil_from_days(days);
        assert!((1..=12).contains(&month));
        assert!((1..=31).contains(&day));
        assert!(weekday_from_days(days) < 7);
    }
}
