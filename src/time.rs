use crate::error::{Error, Result};
use jiff::{
    Timestamp,
    civil::{Date, DateTime},
    tz::TimeZone,
};

pub const MINUTE_MS: i64 = 60_000;
pub const DAY_MS: i64 = 24 * 60 * MINUTE_MS;

pub fn timestamp(ms: i64) -> Result<Timestamp> {
    Timestamp::from_millisecond(ms).map_err(Error::invalid)
}

pub fn text(ms: i64) -> Result<String> {
    Ok(timestamp(ms)?.to_string())
}

pub fn zone(name: &str) -> Result<TimeZone> {
    TimeZone::get(name).map_err(Error::invalid)
}

pub fn date(text: &str) -> Result<Date> {
    let value: Date = text.parse().map_err(Error::invalid)?;
    if value.to_string() != text {
        return Err(Error::invalid("expected date YYYY-MM-DD"));
    }
    Ok(value)
}

pub fn midnight(date: Date, zone: &TimeZone) -> Result<i64> {
    Ok(zone
        .to_zoned(date.at(0, 0, 0, 0))
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

pub fn day_of(ms: i64, zone: &TimeZone) -> Result<Date> {
    Ok(timestamp(ms)?.to_zoned(zone.clone()).date())
}

pub fn parse_in(text: &str, zone: &TimeZone) -> Result<i64> {
    if let Ok(time) = text.parse::<Timestamp>() {
        return Ok(time.as_millisecond());
    }
    let local: DateTime = text.parse().map_err(Error::invalid)?;
    Ok(zone
        .to_ambiguous_zoned(local)
        .unambiguous()
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

pub fn window(from: i64, to: i64) -> Result<()> {
    timestamp(from)?;
    timestamp(to)?;
    if from >= to || to - from > 366 * DAY_MS {
        return Err(Error::invalid(
            "expected a nonempty window of at most 366 days",
        ));
    }
    Ok(())
}
