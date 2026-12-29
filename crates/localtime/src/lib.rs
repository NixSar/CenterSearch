//! The local time offset in force at a given moment, by the system's time
//! zone rules for that date, so a date in summer and one in winter each get
//! their own local time.
//!
//! The search window uses it to show dates, and the service to read dates
//! in search terms. Both run on the same computer, so the same rules apply.
//!
//! [`Zone::now`] reads the rules once; [`Zone::offset_at`] then uses that
//! copy, so a screen of rows reads them once, not once per row.

/// The system's time zone rules, as read by [`Zone::now`].
#[derive(Clone, Copy)]
pub struct Zone {
    #[cfg(windows)]
    rules: Option<windows_sys::Win32::System::Time::DYNAMIC_TIME_ZONE_INFORMATION>,
}

impl Zone {
    /// Reads the system's time zone rules as they are now. A change to the
    /// system's time zone shows in the next `Zone` read.
    #[cfg(windows)]
    pub fn now() -> Zone {
        use windows_sys::Win32::System::Time::{
            DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, TIME_ZONE_ID_INVALID,
        };
        // SAFETY: plain data the call fills; the pointer is to a local that
        // lives through the call.
        unsafe {
            let mut rules: DYNAMIC_TIME_ZONE_INFORMATION = std::mem::zeroed();
            let ok = GetDynamicTimeZoneInformation(&mut rules) != TIME_ZONE_ID_INVALID;
            Zone {
                rules: ok.then_some(rules),
            }
        }
    }

    /// Reads the system's time zone rules as they are now. A change to the
    /// system's time zone shows in the next `Zone` read.
    #[cfg(not(windows))]
    pub fn now() -> Zone {
        // The `libc` crate does not declare it: `void tzset(void)` in C.
        unsafe extern "C" {
            fn tzset();
        }
        // SAFETY: `tzset` takes nothing and reloads the C library's copy of
        // the time zone rules, which `localtime_r` then uses. It reads the
        // environment (`TZ`), which is unsound only while another thread
        // changes the environment; nothing in CenterSearch does (no
        // `std::env::set_var`). Keep it that way in the window and the
        // service, and in the libraries they use.
        unsafe { tzset() };
        Zone {}
    }

    /// Seconds to add to `utc` (seconds since 1970-01-01 00:00 UTC) to get
    /// the local time at that moment. 0 when the system cannot say.
    #[cfg(windows)]
    pub fn offset_at(&self, utc: i64) -> i64 {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::System::Time::{
            FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
        };

        /// 100-nanosecond steps from 1601-01-01 to 1970-01-01.
        const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
        const STEPS: i64 = 10_000_000;

        let Some(rules) = &self.rules else {
            return 0;
        };
        // "Adjust for daylight saving time automatically" turned off: the
        // clock stays on standard time all year.
        if rules.DynamicDaylightTimeDisabled {
            return -i64::from(rules.Bias + rules.StandardBias) * 60;
        }
        let Some(ticks) = utc
            .checked_mul(STEPS)
            .and_then(|t| t.checked_add(EPOCH_DIFF))
            .filter(|t| *t >= 0)
        else {
            return 0;
        };
        let utc_file = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        // SAFETY: all values are plain data the calls fill; every pointer
        // is to a local, or to `rules`, that lives through the call.
        unsafe {
            let mut utc_sys: SYSTEMTIME = std::mem::zeroed();
            let mut local_sys: SYSTEMTIME = std::mem::zeroed();
            let mut local_file: FILETIME = std::mem::zeroed();
            if FileTimeToSystemTime(&utc_file, &mut utc_sys) == 0
                || SystemTimeToTzSpecificLocalTimeEx(rules, &utc_sys, &mut local_sys) == 0
                || SystemTimeToFileTime(&local_sys, &mut local_file) == 0
            {
                return 0;
            }
            let local =
                (i64::from(local_file.dwHighDateTime) << 32) | i64::from(local_file.dwLowDateTime);
            (local - ticks) / STEPS
        }
    }

    /// Seconds to add to `utc` (seconds since 1970-01-01 00:00 UTC) to get
    /// the local time at that moment. 0 when the system cannot say.
    #[cfg(not(windows))]
    // `time_t` and the offset are 64 bits on 64-bit Linux and narrower on
    // some 32-bit systems, so the conversions stay.
    #[allow(irrefutable_let_patterns, clippy::useless_conversion)]
    pub fn offset_at(&self, utc: i64) -> i64 {
        let Ok(t) = libc::time_t::try_from(utc) else {
            return 0;
        };
        // SAFETY: `localtime_r` fills the `tm` given, which lives through
        // the call; `t` is read only.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&t, &mut tm).is_null() {
                return 0;
            }
            i64::from(tm.tm_gmtoff)
        }
    }
}

/// [`Zone::offset_at`] with the rules read just now: for a single date.
pub fn offset_at(utc: i64) -> i64 {
    Zone::now().offset_at(utc)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-01-15 12:00 UTC and 2026-07-15 12:00 UTC.
    const WINTER: i64 = 1_768_478_400;
    const SUMMER: i64 = 1_784_116_800;

    /// The offsets are whole quarter hours within a day of UTC, and winter
    /// and summer each get the offset the system gives for that date. On a
    /// computer whose zone has daylight saving they differ; the test then
    /// also checks they differ by the zone's own daylight shift.
    #[test]
    fn each_date_gets_its_own_offset() {
        let zone = Zone::now();
        for t in [WINTER, SUMMER] {
            let o = zone.offset_at(t);
            assert!(o.abs() <= 14 * 3600, "{o}");
            assert_eq!(o % 900, 0, "{o}");
            assert_eq!(o, offset_at(t), "a kept zone and a fresh read agree");
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
            // SAFETY: plain data filled by the call.
            let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: `tz` is a valid out pointer.
            unsafe { GetTimeZoneInformation(&mut tz) };
            // With automatic daylight saving turned off the clock stays on
            // standard time, so both dates get the same offset.
            let automatic = zone.rules.is_some_and(|r| !r.DynamicDaylightTimeDisabled);
            if automatic && tz.DaylightDate.wMonth != 0 && tz.DaylightBias != 0 {
                let shift = -i64::from(tz.DaylightBias) * 60;
                let diff = (zone.offset_at(SUMMER) - zone.offset_at(WINTER)).abs();
                assert_eq!(diff, shift.abs(), "summer and winter differ by the shift");
            }
        }
    }

    #[test]
    fn times_the_system_cannot_handle_give_zero() {
        assert_eq!(offset_at(i64::MAX), 0);
        #[cfg(windows)]
        assert_eq!(offset_at(-20_000_000_000), 0, "before 1601");
    }
}
