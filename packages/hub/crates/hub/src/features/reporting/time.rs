//! Report time selectors and calendar buckets: durations such as `7d`,
//! instants as Unix seconds, `YYYY-MM-DD` or RFC 3339, and UTC day and ISO
//! week labels. Pure functions over Unix seconds.

const DAY: u64 = 86_400;

/// Seconds in a duration such as `90s`, `30m`, `24h`, `7d` or `2w`.
pub(crate) fn duration(value: &str) -> Result<u64, String> {
    let value = value.trim();
    let split = value
        .find(|character: char| !character.is_ascii_digit())
        .ok_or_else(|| format!("'{value}' needs a unit: s, m, h, d or w"))?;
    let (amount, unit) = value.split_at(split);
    let amount: u64 = amount
        .parse()
        .map_err(|_| format!("'{value}' must start with a whole number"))?;
    let scale = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => DAY,
        "w" => 7 * DAY,
        _ => return Err(format!("'{value}' needs a unit: s, m, h, d or w")),
    };
    amount
        .checked_mul(scale)
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| format!("'{value}' must be a positive duration"))
}

/// Unix seconds from Unix seconds, a UTC date (`2026-12-01`) or an RFC 3339
/// time (`2026-12-01T09:30:00Z`, `2026-12-01T09:30:00.5+02:00`).
pub(crate) fn instant(value: &str) -> Result<u64, String> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value
            .parse()
            .map_err(|_| format!("'{value}' is out of range"));
    }
    let invalid =
        || format!("'{value}' is not Unix seconds, a YYYY-MM-DD date or an RFC 3339 time");
    if !value.is_char_boundary(value.len().min(10)) {
        return Err(invalid());
    }
    let (date, rest) = value.split_at(value.len().min(10));
    let seconds = date_seconds(date).ok_or_else(invalid)?;
    if rest.is_empty() {
        return u64::try_from(seconds).map_err(|_| invalid());
    }
    let rest = rest.strip_prefix(['T', 't', ' ']).ok_or_else(invalid)?;
    let (clock, offset) = split_offset(rest).ok_or_else(invalid)?;
    let clock = clock_seconds(clock).ok_or_else(invalid)?;
    u64::try_from(seconds + clock - offset).map_err(|_| invalid())
}

fn split_offset(rest: &str) -> Option<(&str, i64)> {
    if let Some(clock) = rest.strip_suffix(['Z', 'z']) {
        return Some((clock, 0));
    }
    let at = rest.rfind(['+', '-'])?;
    let (clock, offset) = rest.split_at(at);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let (hours, minutes) = offset[1..].split_once(':')?;
    let hours: i64 = two_digits(hours)?;
    let minutes: i64 = two_digits(minutes)?;
    (hours < 24 && minutes < 60).then_some((clock, sign * (hours * 3_600 + minutes * 60)))
}

fn clock_seconds(clock: &str) -> Option<i64> {
    let clock = clock.split_once('.').map_or(clock, |(whole, fraction)| {
        if !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            whole
        } else {
            ""
        }
    });
    let mut parts = clock.split(':');
    let hours: i64 = two_digits(parts.next()?)?;
    let minutes: i64 = two_digits(parts.next()?)?;
    let seconds: i64 = two_digits(parts.next()?)?;
    (parts.next().is_none() && hours < 24 && minutes < 60 && seconds < 61)
        .then_some(hours * 3_600 + minutes * 60 + seconds)
}

fn two_digits(value: &str) -> Option<i64> {
    (value.len() == 2 && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn date_seconds(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || year.len() != 4
        || ![year, month, day]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let (year, month, day): (i64, i64, i64) =
        (year.parse().ok()?, two_digits(month)?, two_digits(day)?);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => return None,
    };
    (1..=days_in_month)
        .contains(&day)
        .then(|| days_from_civil(year, month, day) * 86_400)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days(seconds: u64) -> i64 {
    i64::try_from(seconds / DAY).unwrap_or(i64::MAX / 2)
}

/// The UTC minute, such as `2026-12-18 10:30`.
pub(crate) fn minute(seconds: u64) -> String {
    let within = seconds % DAY;
    format!(
        "{} {:02}:{:02}",
        day(seconds),
        within / 3_600,
        within % 3_600 / 60
    )
}

/// The UTC calendar day, such as `2026-12-18`.
pub(crate) fn day(seconds: u64) -> String {
    let (year, month, day) = civil_from_days(days(seconds));
    format!("{year:04}-{month:02}-{day:02}")
}

/// The ISO 8601 week, such as `2026-W51`; weeks start on Monday in UTC.
pub(crate) fn week(seconds: u64) -> String {
    let days = days(seconds);
    // 1970-01-01 was a Thursday: index 3 when Monday is 0.
    let weekday = (days + 3).rem_euclid(7);
    let thursday = days - weekday + 3;
    let (year, _, _) = civil_from_days(thursday);
    let week = (thursday - days_from_civil(year, 1, 1)) / 7 + 1;
    format!("{year:04}-W{week:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_take_one_unit_and_refuse_zero_or_unknown_units() {
        assert_eq!(duration("90s"), Ok(90));
        assert_eq!(duration("30m"), Ok(1_800));
        assert_eq!(duration("24h"), Ok(86_400));
        assert_eq!(duration("7d"), Ok(604_800));
        assert_eq!(duration("2w"), Ok(1_209_600));
        for invalid in [
            "",
            "7",
            "d",
            "0d",
            "7y",
            "1.5h",
            "-1d",
            "99999999999999999999w",
        ] {
            assert!(duration(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn instants_accept_unix_dates_and_rfc3339_offsets() {
        assert_eq!(instant("1797574188"), Ok(1_797_574_188));
        assert_eq!(instant("1970-01-01"), Ok(0));
        assert_eq!(instant("2026-12-18"), Ok(1_797_552_000));
        assert_eq!(instant("2026-12-18T10:30:00Z"), Ok(1_797_589_800));
        assert_eq!(instant("2026-12-18T12:30:00.250+02:00"), Ok(1_797_589_800));
        assert_eq!(instant("2026-12-18t05:30:00-05:00"), Ok(1_797_589_800));
        assert_eq!(instant("2024-02-29"), Ok(1_709_164_800));
        for invalid in [
            "2026-02-29",
            "2026-13-01",
            "2026-12-18T25:00:00Z",
            "2026-12-18T10:30:00",
            "2026-12-18T10:30Z",
            "1969-12-31",
            "yesterday",
            "2026-12-18T10:30:00.Z",
        ] {
            assert!(instant(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn days_and_iso_weeks_follow_utc_calendar_boundaries() {
        assert_eq!(day(1_797_589_800), "2026-12-18");
        assert_eq!(day(0), "1970-01-01");
        assert_eq!(week(1_797_589_800), "2026-W51");
        // 2026-01-01 is a Thursday, so it starts ISO week 1 of 2026.
        assert_eq!(week(instant("2026-01-01").unwrap()), "2026-W01");
        // 2027-01-01 is a Friday in ISO week 53 of 2026.
        assert_eq!(week(instant("2027-01-01").unwrap()), "2026-W53");
        // 2024-12-30 is a Monday in ISO week 1 of 2025.
        assert_eq!(week(instant("2024-12-30").unwrap()), "2025-W01");
    }
}
