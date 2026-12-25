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

pub fn canonical_tz_name(name: &str) -> &str {
    let trimmed = name.trim();
    match trimmed {
        "Z" | "UTC" | "Etc/UTC" | "Etc/GMT" | "GMT" | "Coordinated Universal Time" => "UTC",
        "China Standard Time" => "Asia/Shanghai",
        "Tokyo Standard Time" => "Asia/Tokyo",
        "Korea Standard Time" => "Asia/Seoul",
        "Singapore Standard Time" | "Taipei Standard Time" => "Asia/Singapore",
        "India Standard Time" => "Asia/Kolkata",
        "Eastern Standard Time" | "US Eastern Standard Time" => "America/New_York",
        "Central Standard Time" => "America/Chicago",
        "Mountain Standard Time" | "US Mountain Standard Time" => "America/Denver",
        "Pacific Standard Time" => "America/Los_Angeles",
        "GMT Standard Time" => "Europe/London",
        "W. Europe Standard Time" | "Central European Standard Time" => "Europe/Berlin",
        "Romance Standard Time" => "Europe/Paris",
        "AUS Eastern Standard Time" => "Australia/Sydney",
        "New Zealand Standard Time" => "Pacific/Auckland",
        _ => trimmed,
    }
}

pub fn zone(name: &str) -> Result<TimeZone> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(Error::invalid("timezone name cannot be empty"));
    }
    TimeZone::get(trimmed)
        .or_else(|_| TimeZone::get(canonical_tz_name(trimmed)))
        .map_err(Error::invalid)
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
        .to_ambiguous_zoned(date.at(0, 0, 0, 0))
        .compatible()
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

pub fn end_of_day_utc_stamp(date: Date, zone: &TimeZone) -> Result<String> {
    let end_instant = zone
        .to_ambiguous_zoned(date.at(23, 59, 59, 0))
        .compatible()
        .map_err(Error::invalid)?
        .timestamp();
    Ok(end_instant.strftime("%Y%m%dT%H%M%SZ").to_string())
}

pub fn day_of(ms: i64, zone: &TimeZone) -> Result<Date> {
    Ok(timestamp(ms)?.to_zoned(zone.clone()).date())
}

/// Parse an RFC 3339 instant or zone-local DateTime using RFC 5545 §3.3.5
/// compatible DST disambiguation (shifts across spring-forward gaps and picks
/// the earlier offset during fall-back folds).
pub fn parse_in(text: &str, zone: &TimeZone) -> Result<i64> {
    if let Ok(time) = text.parse::<Timestamp>() {
        return Ok(time.as_millisecond());
    }
    let local: DateTime = text.parse().map_err(Error::invalid)?;
    Ok(zone
        .to_ambiguous_zoned(local)
        .compatible()
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

/// Strict variant of [`parse_in`] that rejects ambiguous fold or skipped gap civil times.
pub fn parse_in_strict(text: &str, zone: &TimeZone) -> Result<i64> {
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
    if from >= to || to.saturating_sub(from) > 366 * DAY_MS {
        return Err(Error::invalid(
            "expected a nonempty window of at most 366 days",
        ));
    }
    Ok(())
}
