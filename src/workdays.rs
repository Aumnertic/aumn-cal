//! Official day status: public holidays (休) and make-up workdays (班).
//!
//! Only exceptions to the normal Monday–Friday rule are stored. Each year is
//! replaced as a whole when its notice changes, so a corrected notice also
//! removes dates that are no longer special.

use crate::{
    config::{self, Workdays},
    db::{self, Db},
    error::{Error, Result},
    time,
};
use anyhow::{Context, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::Duration};
use tokio::task::JoinHandle;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Day {
    pub date: String,
    pub off_day: bool,
    pub name: String,
}

#[derive(Deserialize)]
struct Notice {
    year: i16,
    days: Vec<NoticeDay>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoticeDay {
    name: String,
    date: String,
    is_off_day: bool,
}

/// Parse one year of the holiday-cn JSON format, sorted by date.
pub fn parse(text: &str, year: i16) -> anyhow::Result<Vec<Day>> {
    let notice: Notice = serde_json::from_str(text).context("parse workday notice")?;
    ensure!(
        notice.year == year,
        "workday notice is for {}, not {year}",
        notice.year
    );
    let mut days = notice
        .days
        .into_iter()
        .map(|day| {
            let date = time::date(&day.date)?;
            ensure!(
                (date.year() - year).abs() <= 1,
                "workday {date} is outside the {year} notice"
            );
            ensure!(!day.name.trim().is_empty(), "workday {date} has no name");
            Ok(Day {
                date: date.to_string(),
                off_day: day.is_off_day,
                name: day.name,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    days.sort_by(|a, b| a.date.cmp(&b.date));
    days.dedup_by(|a, b| a.date == b.date);
    Ok(days)
}

fn year_days(conn: &Connection, year: i16) -> Result<Vec<Day>> {
    let mut statement =
        conn.prepare_cached("SELECT date,off_day,name FROM workdays WHERE year=?1 ORDER BY date")?;
    Ok(statement
        .query_map([year], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Day> {
    Ok(Day {
        date: row.get(0)?,
        off_day: row.get(1)?,
        name: row.get(2)?,
    })
}

/// Replace a year's exceptions. Returns whether anything changed; only real
/// changes advance the change clock, which wakes connected browsers.
pub fn replace(db: &Db, year: i16, days: &[Day]) -> Result<bool> {
    db.write(|tx| {
        let stored = year_days(tx, year)?;
        if stored == days {
            return Ok(false);
        }
        // Compare only rows this notice can own. The upsert below ignores dates
        // already covered by a newer notice, so they must not trigger SSE either.
        let shadowed = tx
            .prepare_cached("SELECT date FROM workdays WHERE year > ?1")?
            .query_map([year], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        if stored
            .iter()
            .eq(days.iter().filter(|day| !shadowed.contains(&day.date)))
        {
            return Ok(false);
        }
        let now = db::change_time(tx)?;
        tx.execute("DELETE FROM workdays WHERE year=?1", [year])?;
        // A date listed by an adjacent year's notice keeps the newer notice.
        let mut insert = tx.prepare_cached(
            "INSERT INTO workdays(date,year,off_day,name,updated_at_ms) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(date) DO UPDATE SET year=excluded.year,off_day=excluded.off_day,
               name=excluded.name,updated_at_ms=excluded.updated_at_ms
             WHERE excluded.year >= workdays.year",
        )?;
        for day in days {
            insert.execute(params![day.date, year, day.off_day, day.name, now])?;
        }
        Ok(true)
    })
}

/// Exceptions within `[from, to)`; either bound may be omitted.
pub fn range(conn: &Connection, from: Option<&str>, to: Option<&str>) -> Result<Vec<Day>> {
    for bound in [from, to].into_iter().flatten() {
        time::date(bound)?;
    }
    if let (Some(from), Some(to)) = (from, to)
        && from >= to
    {
        return Err(Error::invalid("from must precede to"));
    }
    let mut statement = conn.prepare_cached(
        "SELECT date,off_day,name FROM workdays
         WHERE (?1 IS NULL OR date>=?1) AND (?2 IS NULL OR date<?2) ORDER BY date",
    )?;
    Ok(statement
        .query_map(params![from, to], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

async fn fetch(
    client: &reqwest::Client,
    settings: &Workdays,
    year: i16,
) -> anyhow::Result<Option<Vec<Day>>> {
    let response = client.get(settings.url_for(year)?).send().await?;
    // A notice is published around November; until then the next year is missing.
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let text = response.error_for_status()?.text().await?;
    Ok(Some(parse(&text, year)?))
}

/// Fetch and store the given years. Returns false if any year failed.
pub async fn refresh(
    db: &Db,
    client: &reqwest::Client,
    settings: &Workdays,
    years: &[i16],
) -> bool {
    // Apply newer corrections before older notices, so a withdrawn
    // cross-year override falls back to the older entry in the same refresh.
    let mut years = years.to_vec();
    years.sort_unstable_by(|a, b| b.cmp(a));
    let mut ok = true;
    for year in years {
        let result = match fetch(client, settings, year).await {
            Ok(Some(days)) => {
                let db = db.clone();
                db.run(move |db| replace(db, year, &days))
                    .await
                    .map(Some)
                    .map_err(anyhow::Error::from)
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        };
        match result {
            Ok(Some(true)) => tracing::info!(year, "workday notice updated"),
            Ok(_) => {}
            Err(error) => {
                ok = false;
                tracing::warn!(year, %error, "workday notice refresh failed");
            }
        }
    }
    ok
}

pub fn spawn(
    db: Db,
    settings: Workdays,
    timezone: String,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    if !settings.enabled {
        return Ok(None);
    }
    // Not latency sensitive; slow proxies and CDNs still deliver within these bounds.
    let client = config::http_client()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(45))
        .build()?;
    let zone = time::zone(&timezone)?;
    Ok(Some(tokio::spawn(async move {
        loop {
            let year = jiff::Timestamp::now().to_zoned(zone.clone()).year();
            let ok = refresh(&db, &client, &settings, &[year, year + 1]).await;
            let wait = if ok { 12 * 60 * 60 } else { 10 * 60 };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    })))
}
