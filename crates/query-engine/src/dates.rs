//! `dm:` and `dc:` values: `today`, `yesterday`, `2026`, `2026-11`,
//! `2026-11-05`, month names (`march`, `mar`), weekday names (`monday`,
//! `mon`), ages (`7days`), ranges `A..B`, and `>`, `>=`, `<`, `<=` before
//! any of them. Dates are local time, each with the offset in force on that
//! date, so a summer date searched in winter starts at its own midnight.
//!
//! - A month name is the most recent such month, this one included.
//! - A weekday name is the most recent such day, today included.
//! - An age (`7days`, `3months`, units years, months, weeks, days, hours,
//!   minutes, seconds, also without the s) is the moment that long before
//!   now. On its own it means from that moment on, as Everything's
//!   `dm:7days`, "modified in the last 7 days" (voidtools, "Searching" and
//!   "Search Functions"); a file dated in the future
//!   matches too. With `>`, `<` or `..` it is used as that moment.

use crate::parse::Clock;

const DAY: i64 = 86_400;

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Monday first.
const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// Times from `.0` up to, not including, `.1`, in seconds since
/// 1970-01-01 00:00 UTC.
pub(crate) fn parse(value: &str, clock: &Clock) -> Result<(i64, i64), &'static str> {
    let v = value.trim().to_ascii_lowercase();
    // On its own, an age is the same as `>=` before it: a file dated in
    // the future (a camera with a wrong clock) still matches.
    if let Some(moment) = age(&v, clock) {
        return Ok((moment?, i64::MAX));
    }
    if let Some((a, b)) = v.split_once("..") {
        let (lo, _) = span(a, clock)?;
        let (_, hi) = span(b, clock)?;
        if lo >= hi {
            return Err("the range ends before it starts");
        }
        return Ok((lo, hi));
    }
    if let Some(rest) = v.strip_prefix(">=") {
        return Ok((span(rest, clock)?.0, i64::MAX));
    }
    if let Some(rest) = v.strip_prefix("<=") {
        return Ok((i64::MIN, span(rest, clock)?.1));
    }
    if let Some(rest) = v.strip_prefix('>') {
        return Ok((span(rest, clock)?.1, i64::MAX));
    }
    if let Some(rest) = v.strip_prefix('<') {
        return Ok((i64::MIN, span(rest, clock)?.0));
    }
    span(&v, clock)
}

/// The local time now, in seconds since 1970-01-01 00:00 counted on the
/// local clock.
fn local_now(clock: &Clock) -> i64 {
    clock.now + (clock.offset_at)(clock.now)
}

/// The first moment, in UTC, at which the local clock shows `local` or
/// later (`local` counted in seconds since 1970-01-01 00:00 on the local
/// clock), by the offset in force at that moment:
///
/// - when the clock shows `local` once, that moment;
/// - when the clock is put back and shows `local` twice, the first;
/// - when the clock is put forward over `local`, so it never shows it,
///   the moment it was put forward.
fn utc_of_local(local: i64, clock: &Clock) -> i64 {
    let offset_at = clock.offset_at;
    let shown = |t: i64| t + offset_at(t);
    // Offsets are within a day of UTC, so the offsets in force a day
    // before and a day after `local` are those on either side of a clock
    // change near it. This assumes at most one change within a day either
    // side; with two, the result can be off by the size of a change.
    let before = local - offset_at(local - DAY);
    let after = local - offset_at(local + DAY);
    let at = local - offset_at(local);
    if let Some(t) = [before, after, at]
        .into_iter()
        .filter(|t| shown(*t) == local)
        .min()
    {
        return t;
    }
    // Never shown: the clock was put forward between the two. Look for the
    // first moment between them that shows `local` or later.
    let (mut lo, mut hi) = (before.min(after), before.max(after));
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if shown(mid) >= local {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// The whole of one day, month or year, in UTC seconds.
fn span(s: &str, clock: &Clock) -> Result<(i64, i64), &'static str> {
    let s = s.trim();
    // Each boundary gets the offset in force at that boundary, so a summer
    // date searched in winter starts at its own local midnight.
    let local_midnight = |days: i64| utc_of_local(days * DAY, clock);
    match s {
        "today" | "yesterday" => {
            let today = local_now(clock).div_euclid(DAY);
            let day = if s == "today" { today } else { today - 1 };
            return Ok((local_midnight(day), local_midnight(day + 1)));
        }
        _ => {}
    }
    if let Some(moment) = age(s, clock) {
        let t = moment?;
        return Ok((t, t.saturating_add(1)));
    }
    let local_today = local_now(clock).div_euclid(DAY);
    if let Some(m) = name_index(&MONTHS, s) {
        let (y, this_month, _) = civil_from_days(local_today);
        let m = m as i64 + 1;
        let y = if m <= this_month { y } else { y - 1 };
        let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        return Ok((
            local_midnight(days_from_civil(y, m, 1)),
            local_midnight(days_from_civil(ny, nm, 1)),
        ));
    }
    if let Some(w) = name_index(&WEEKDAYS, s) {
        // 1970-01-01 was a Thursday, day 3 counting Monday as 0.
        let today = (local_today + 3).rem_euclid(7);
        let day = local_today - (today - w as i64).rem_euclid(7);
        return Ok((local_midnight(day), local_midnight(day + 1)));
    }
    let parts: Vec<&str> = s.split('-').collect();
    let num = |p: &str, len: usize| -> Result<i64, &'static str> {
        if p.len() != len || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(FORMS);
        }
        p.parse().map_err(|_| "bad date")
    };
    match parts.as_slice() {
        [y] => {
            let y = num(y, 4)?;
            Ok((
                local_midnight(days_from_civil(y, 1, 1)),
                local_midnight(days_from_civil(y + 1, 1, 1)),
            ))
        }
        [y, m] => {
            let (y, m) = (num(y, 4)?, num(m, 2)?);
            if !(1..=12).contains(&m) {
                return Err("there is no such month");
            }
            let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            Ok((
                local_midnight(days_from_civil(y, m, 1)),
                local_midnight(days_from_civil(ny, nm, 1)),
            ))
        }
        [y, m, d] => {
            let (y, m, d) = (num(y, 4)?, num(m, 2)?, num(d, 2)?);
            if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
                return Err("there is no such day");
            }
            let day = days_from_civil(y, m, d);
            Ok((local_midnight(day), local_midnight(day + 1)))
        }
        _ => Err(FORMS),
    }
}

const FORMS: &str = "dates are written 2026, 2026-11, 2026-11-05, today, march, monday or 7days";

/// Which of `names` `s` is: the whole name, or its first three letters.
fn name_index(names: &[&str], s: &str) -> Option<usize> {
    names
        .iter()
        .position(|n| s == *n || (s.len() == 3 && n.starts_with(s)))
}

/// An age such as `7days`: `None` when `s` is not written as one, else the
/// moment that long before now.
fn age(s: &str, clock: &Clock) -> Option<Result<i64, &'static str>> {
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    if split == 0 {
        return None;
    }
    let (num, unit) = s.split_at(split);
    let unit = unit.strip_suffix('s').unwrap_or(unit);
    let seconds = match unit {
        "second" => 1,
        "minute" => 60,
        "hour" => 3_600,
        "day" => DAY,
        "week" => 7 * DAY,
        "month" | "year" => 0,
        _ => return None,
    };
    let Ok(n) = num.parse::<i64>() else {
        return Some(Err("the number is too large"));
    };
    if n > 1_000_000 {
        return Some(Err("the number is too large"));
    }
    if seconds > 0 {
        return Some(Ok(clock.now - n * seconds));
    }
    // Months and years go back by the calendar, in local time; a day past
    // the end of the month lands on its last day. The local time of day is
    // kept, with the offset in force on the day landed on.
    let local = local_now(clock);
    let (y, m, d) = civil_from_days(local.div_euclid(DAY));
    let months = if unit == "year" { n * 12 } else { n };
    let total = y * 12 + (m - 1) - months;
    let (y, m) = (total.div_euclid(12), total.rem_euclid(12) + 1);
    let d = d.min(days_in_month(y, m));
    Some(Ok(utc_of_local(
        days_from_civil(y, m, d) * DAY + local.rem_euclid(DAY),
        clock,
    )))
}

/// The date of a day counted from 1970-01-01 (Howard Hinnant's
/// "civil_from_days" method).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Days since 1970-01-01 of a date in the proleptic Gregorian calendar
/// (Howard Hinnant's "days_from_civil" method).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_hour_ahead(_: i64) -> i64 {
        3_600
    }

    fn utc(_: i64) -> i64 {
        0
    }

    /// 2026-12-02 15:00 UTC, one hour ahead (central Europe in winter).
    const CLOCK: Clock = Clock {
        now: 1_796_223_600,
        offset_at: &one_hour_ahead,
    };

    #[test]
    fn calendar() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 12, 2) * DAY, 1_796_169_600);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2100, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        for z in [-800_000, -1, 0, 59, 11_016, 11_017, 20_789, 2_000_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(civil_from_days(20_789), (2026, 12, 2));
    }

    /// A stand-in for central European time in 2026: one hour ahead of
    /// UTC, two hours from 2026-03-29 01:00 UTC to 2026-10-25 01:00 UTC
    /// (the last Sundays of March and October at 01:00 UTC, the EU rule of
    /// Directive 2000/84/EC). Only 2026 is modelled.
    fn central_europe(utc: i64) -> i64 {
        let summer_from = days_from_civil(2026, 3, 29) * DAY + 3_600;
        let summer_until = days_from_civil(2026, 10, 25) * DAY + 3_600;
        if (summer_from..summer_until).contains(&utc) {
            7_200
        } else {
            3_600
        }
    }

    /// A zone that puts its clock forward from UTC to one hour ahead at
    /// 2026-04-01 00:00 UTC, so 2026-04-01 00:00 local never happens.
    fn forward_at_midnight(utc: i64) -> i64 {
        if utc < days_from_civil(2026, 4, 1) * DAY {
            0
        } else {
            3_600
        }
    }

    /// A zone that puts its clock back from one hour ahead to UTC at
    /// 2026-10-25 00:00 UTC, so 2026-10-25 00:00 local happens twice.
    fn back_at_midnight(utc: i64) -> i64 {
        if utc < days_from_civil(2026, 10, 25) * DAY {
            3_600
        } else {
            0
        }
    }

    #[test]
    fn each_date_gets_the_offset_in_force_on_it() {
        // 2026-12-02 15:00 UTC: winter, one hour ahead.
        let winter = Clock {
            now: CLOCK.now,
            offset_at: &central_europe,
        };
        // A summer day searched in winter starts at its own local midnight,
        // two hours before UTC midnight, not one.
        let july_1 = days_from_civil(2026, 7, 1) * DAY;
        assert_eq!(
            parse("2026-07-01", &winter),
            Ok((july_1 - 7_200, july_1 + DAY - 7_200))
        );
        assert_eq!(parse("july", &winter).unwrap().0, july_1 - 7_200);
        // A range over the clock change: winter start, summer end.
        let march_1 = days_from_civil(2026, 3, 1) * DAY;
        let may_1 = days_from_civil(2026, 5, 1) * DAY;
        assert_eq!(
            parse("2026-03..2026-04", &winter),
            Ok((march_1 - 3_600, may_1 - 7_200))
        );
        // The day of the change is 23 hours long.
        let (lo, hi) = parse("2026-03-29", &winter).unwrap();
        assert_eq!(hi - lo, DAY - 3_600);
        // Six months back from winter lands in summer, at the same local
        // time of day (16:00 local, 14:00 UTC).
        assert_eq!(
            parse("6months", &winter).unwrap().0,
            days_from_civil(2026, 6, 2) * DAY + 14 * 3_600
        );
        // `today` and ages in days are unchanged by the zone's rules.
        let today = days_from_civil(2026, 12, 2) * DAY - 3_600;
        assert_eq!(parse("today", &winter), Ok((today, today + DAY)));
        assert_eq!(
            parse("7days", &winter),
            Ok((winter.now - 7 * DAY, i64::MAX))
        );
    }

    #[test]
    fn a_midnight_that_never_happens_starts_the_day_at_the_change() {
        let clock = Clock {
            now: days_from_civil(2026, 12, 2) * DAY,
            offset_at: &forward_at_midnight,
        };
        let change = days_from_civil(2026, 4, 1) * DAY;
        assert_eq!(parse("2026-04", &clock).unwrap().0, change);
        assert_eq!(parse("2026-03", &clock).unwrap().1, change);
        assert_eq!(
            parse("2026-04-01", &clock),
            Ok((change, change + DAY - 3_600))
        );
    }

    #[test]
    fn a_midnight_that_happens_twice_starts_the_day_at_the_first() {
        let clock = Clock {
            now: days_from_civil(2026, 12, 2) * DAY,
            offset_at: &back_at_midnight,
        };
        let change = days_from_civil(2026, 10, 25) * DAY;
        let first_midnight = change - 3_600;
        assert_eq!(
            parse("2026-10-25", &clock),
            Ok((first_midnight, change + DAY))
        );
        assert_eq!(parse("2026-10-24", &clock).unwrap().1, first_midnight);
    }

    #[test]
    fn months_back_land_inside_the_month() {
        // 2026-03-31 12:00 UTC, local time equal to UTC.
        let clock = Clock {
            now: days_from_civil(2026, 3, 31) * DAY + 43_200,
            offset_at: &utc,
        };
        let feb_28 = days_from_civil(2026, 2, 28) * DAY + 43_200;
        assert_eq!(parse("1month", &clock).unwrap().0, feb_28);
        assert_eq!(
            parse("13months", &clock).unwrap().0,
            days_from_civil(2025, 2, 28) * DAY + 43_200
        );
        // In March, December is last year's.
        assert_eq!(
            parse("december", &clock).unwrap().0,
            days_from_civil(2025, 12, 1) * DAY
        );
        assert_eq!(
            parse("march", &clock).unwrap().0,
            days_from_civil(2026, 3, 1) * DAY
        );
    }

    #[test]
    fn forms() {
        let midnight = 1_796_169_600 - 3_600;
        assert_eq!(parse("today", &CLOCK), Ok((midnight, midnight + DAY)));
        assert_eq!(parse("yesterday", &CLOCK), Ok((midnight - DAY, midnight)));
        assert_eq!(parse("2026-12-02", &CLOCK), Ok((midnight, midnight + DAY)));
        let (lo, hi) = parse("2026-02", &CLOCK).unwrap();
        assert_eq!((hi - lo) / DAY, 28);
        let (lo, hi) = parse("2024", &CLOCK).unwrap();
        assert_eq!((hi - lo) / DAY, 366);
        let (lo, hi) = parse("2026-11..2026-12-02", &CLOCK).unwrap();
        assert_eq!(hi, midnight + DAY);
        assert_eq!((hi - lo) / DAY, 32);
        assert_eq!(parse(">=today", &CLOCK), Ok((midnight, i64::MAX)));
        assert_eq!(parse(">today", &CLOCK), Ok((midnight + DAY, i64::MAX)));
        assert_eq!(parse("<today", &CLOCK), Ok((i64::MIN, midnight)));
        assert_eq!(parse("<=today", &CLOCK), Ok((i64::MIN, midnight + DAY)));
        // Wednesday 2026-12-02, 16:00 local time.
        assert_eq!(parse("wednesday", &CLOCK), Ok((midnight, midnight + DAY)));
        assert_eq!(parse("Wed", &CLOCK), Ok((midnight, midnight + DAY)));
        assert_eq!(
            parse("monday", &CLOCK),
            Ok((midnight - 2 * DAY, midnight - DAY))
        );
        assert_eq!(
            parse("thursday", &CLOCK),
            Ok((midnight - 6 * DAY, midnight - 5 * DAY))
        );
        assert_eq!(
            parse("dec", &CLOCK),
            Ok((midnight - DAY, midnight + 30 * DAY))
        );
        let (lo, hi) = parse("january", &CLOCK).unwrap();
        assert_eq!(lo, days_from_civil(2026, 1, 1) * DAY - 3_600);
        assert_eq!((hi - lo) / DAY, 31);
        assert_eq!(parse("7days", &CLOCK), Ok((CLOCK.now - 7 * DAY, i64::MAX)));
        assert_eq!(parse("1day", &CLOCK), parse(">=1day", &CLOCK));
        assert_eq!(parse("2hours", &CLOCK), Ok((CLOCK.now - 7_200, i64::MAX)));
        assert_eq!(parse("1month", &CLOCK).unwrap().0, CLOCK.now - 30 * DAY);
        assert_eq!(parse("1year", &CLOCK).unwrap().0, CLOCK.now - 365 * DAY);
        assert_eq!(
            parse(">7days", &CLOCK),
            Ok((CLOCK.now - 7 * DAY + 1, i64::MAX))
        );
        assert_eq!(parse("<7days", &CLOCK), Ok((i64::MIN, CLOCK.now - 7 * DAY)));
        assert_eq!(
            parse("30days..7days", &CLOCK),
            Ok((CLOCK.now - 30 * DAY, CLOCK.now - 7 * DAY + 1))
        );
        for bad in [
            "2026-13",
            "smarch",
            "7fortnights",
            "99999999999999999999days",
            "2000000years",
            "ju",
            "2026-02-30",
            "26-1-1",
            "soon",
            "",
            "2026-12..2026-01",
            "2026-1",
        ] {
            assert!(parse(bad, &CLOCK).is_err(), "{bad}");
        }
    }
}
