use super::Error;
use time::{Date, Month, Time, UtcOffset};

fn number(text: &str) -> Result<u8, Error> {
    if text.len() != 2 || !text.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Input);
    }
    text.parse().map_err(|_| Error::Input)
}

fn clock(value: &str) -> Result<(Time, UtcOffset), Error> {
    let (time, offset) = if let Some(i) = value.find(['+', '-']) {
        let zone = &value[i..];
        if zone.len() != 6 || zone.as_bytes()[3] != b':' {
            return Err(Error::Input);
        }
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let hours = number(&zone[1..3])?;
        let minutes = number(&zone[4..])?;
        if hours > 23 || minutes > 59 {
            return Err(Error::Input);
        }
        let seconds = sign * (i32::from(hours) * 3600 + i32::from(minutes) * 60);
        (
            &value[..i],
            UtcOffset::from_whole_seconds(seconds).map_err(|_| Error::Input)?,
        )
    } else {
        (value.strip_suffix('Z').unwrap_or(value), UtcOffset::UTC)
    };
    let mut parts = time.split(':');
    let hour = number(parts.next().ok_or(Error::Input)?)?;
    let minute = number(parts.next().ok_or(Error::Input)?)?;
    let seconds = parts.next().unwrap_or("00");
    if parts.next().is_some() {
        return Err(Error::Input);
    }
    let (second, millis) = if let Some((raw, digits)) = seconds.split_once('.') {
        if !(1..=3).contains(&digits.len()) || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return Err(Error::Input);
        }
        (
            number(raw)?,
            format!("{digits:0<3}").parse().map_err(|_| Error::Input)?,
        )
    } else {
        (number(seconds)?, 0)
    };
    Ok((
        Time::from_hms_milli(hour, minute, second, millis).map_err(|_| Error::Input)?,
        offset,
    ))
}

pub(super) fn bound(value: &str, end: bool) -> Result<i64, Error> {
    if !value.is_ascii()
        || value.len() < 10
        || &value[4..5] != "-"
        || &value[7..8] != "-"
        || !value[..4].bytes().all(|c| c.is_ascii_digit())
    {
        return Err(Error::Input);
    }
    let year = value[..4].parse().map_err(|_| Error::Input)?;
    let month = Month::try_from(number(&value[5..7])?).map_err(|_| Error::Input)?;
    let date =
        Date::from_calendar_date(year, month, number(&value[8..10])?).map_err(|_| Error::Input)?;
    let (time, offset) = match &value[10..] {
        "" if end => (
            Time::from_hms_milli(23, 59, 59, 999).map_err(|_| Error::Input)?,
            UtcOffset::UTC,
        ),
        "" => (Time::MIDNIGHT, UtcOffset::UTC),
        tail => clock(tail.strip_prefix('T').ok_or(Error::Input)?)?,
    };
    let nanos = date
        .with_time(time)
        .assume_offset(offset)
        .unix_timestamp_nanos();
    i64::try_from(nanos / 1_000_000).map_err(|_| Error::Input)
}
