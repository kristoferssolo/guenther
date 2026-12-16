use crate::{Result, WrappedError};
use chrono::{DateTime, Utc};
use guenther_f1::ScheduledRace;
use jiff::{
    Timestamp, ToSpan, ZonedDateTime,
    civil::{Date, Weekday},
    tz::TimeZone,
};

/// One race weekend: Friday 00:00 to Monday 00:00 in the chat's time zone,
/// around the race.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Weekend {
    pub round: u32,
    pub name: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl Weekend {
    fn of(race: &ScheduledRace, time_zone: &TimeZone) -> Result<Self> {
        let race_day = zoned(race.start, time_zone)?.date();
        let since_friday = race_day.weekday().since(Weekday::Friday);
        let friday = race_day.checked_sub(i64::from(since_friday).days())?;
        let monday = friday.checked_add(3.days())?;
        Ok(Self {
            round: race.round,
            name: race.name.clone(),
            start: start_of(friday, time_zone)?,
            end: start_of(monday, time_zone)?,
        })
    }

    pub fn contains(&self, time: DateTime<Utc>) -> bool {
        self.start <= time && time < self.end
    }
}

/// The span of a Wrapped season and its race weekends.
///
/// The season runs from 1 January in the chat's time zone to the end of the
/// last race weekend, or to the end of the year without a schedule. A report
/// made earlier stops at the time it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Season {
    pub year: u32,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// When the report was made; weekends that end later are not complete.
    pub now: DateTime<Utc>,
    /// Race weekends in round order.
    pub weekends: Vec<Weekend>,
    sorted_non_overlapping: bool,
}

impl Season {
    /// The `year` season from its `races`, as of `now`.
    ///
    /// # Errors
    ///
    /// Returns an error when a date is out of range for the time zone.
    pub fn new(
        year: u32,
        races: &[ScheduledRace],
        time_zone: &TimeZone,
        now: DateTime<Utc>,
    ) -> Result<Self> {
        let civil_year = i16::try_from(year).map_err(|_| WrappedError::SeasonOutOfRange(year))?;
        let new_year = Date::new(civil_year, 1, 1)?;
        let mut weekends = races
            .iter()
            .map(|race| Weekend::of(race, time_zone))
            .collect::<Result<Vec<_>>>()?;
        weekends.sort_by_key(|weekend| weekend.round);
        let scheduled_end = match weekends.iter().map(|weekend| weekend.end).max() {
            Some(end) => end,
            None => start_of(new_year.checked_add(1.year())?, time_zone)?,
        };
        let sorted_non_overlapping = weekends.windows(2).all(|pair| {
            pair.first()
                .zip(pair.get(1))
                .is_some_and(|(first, second)| first.end <= second.start)
        });
        Ok(Self {
            year,
            start: start_of(new_year, time_zone)?,
            end: scheduled_end.min(now),
            now,
            weekends,
            sorted_non_overlapping,
        })
    }

    /// The index of the weekend that contains `time`.
    pub fn weekend_at(&self, time: DateTime<Utc>) -> Option<usize> {
        if self.sorted_non_overlapping {
            let candidate = self
                .weekends
                .partition_point(|weekend| weekend.start <= time)
                .checked_sub(1)?;
            return self
                .weekends
                .get(candidate)
                .is_some_and(|weekend| weekend.contains(time))
                .then_some(candidate);
        }
        self.weekends
            .iter()
            .position(|weekend| weekend.contains(time))
    }

    /// Whether `time` falls within the season.
    pub fn contains(&self, time: DateTime<Utc>) -> bool {
        self.start <= time && time < self.end
    }

    /// Whether the weekend has ended by the time of the report.
    pub fn is_complete(&self, weekend: &Weekend) -> bool {
        weekend.end <= self.now
    }
}

/// The year of `now` in `time_zone`, the default Wrapped season.
///
/// # Errors
///
/// Returns an error when `now` is out of range.
pub fn current_year(time_zone: &TimeZone, now: DateTime<Utc>) -> Result<u32> {
    let year = zoned(now, time_zone)?.year();
    u32::try_from(year).map_err(|_| WrappedError::TimeOutOfRange)
}

/// `time` in `time_zone`.
///
/// # Errors
///
/// Returns an error when `time` is out of range.
pub fn zoned(time: DateTime<Utc>, time_zone: &TimeZone) -> Result<ZonedDateTime> {
    Ok(to_jiff(time)?.to_zoned_datetime(time_zone.clone()))
}

fn start_of(date: Date, time_zone: &TimeZone) -> Result<DateTime<Utc>> {
    to_chrono(date.to_zoned_datetime(time_zone.clone())?.timestamp())
}

fn to_jiff(time: DateTime<Utc>) -> Result<Timestamp> {
    Ok(Timestamp::from_second(time.timestamp())?)
}

fn to_chrono(time: Timestamp) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp(time.as_second(), 0).ok_or(WrappedError::TimeOutOfRange)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::utc;
    use claims::{assert_ok, assert_some};
    use rstest::rstest;

    fn race(round: u32, start: &str) -> ScheduledRace {
        crate::test_support::race(round, format!("Round {round}"), start)
    }

    fn riga() -> TimeZone {
        assert_ok!(TimeZone::get("Europe/Riga"))
    }

    #[rstest]
    // Sunday afternoon race; Riga is UTC+3 in summer.
    #[case::sunday("2026-06-28T13:00:00Z", "2026-06-25T21:00:00Z", "2026-06-28T21:00:00Z")]
    // Saturday race, as in Bahrain or Saudi Arabia some years.
    #[case::saturday("2026-04-18T17:00:00Z", "2026-04-16T21:00:00Z", "2026-04-19T21:00:00Z")]
    fn weekends_run_from_friday_to_monday_in_the_chat_time_zone(
        #[case] start: &str,
        #[case] weekend_start: &str,
        #[case] weekend_end: &str,
    ) {
        let weekend = assert_ok!(Weekend::of(&race(1, start), &riga()));
        assert_eq!(weekend.start, utc(weekend_start));
        assert_eq!(weekend.end, utc(weekend_end));
    }

    #[test]
    fn weekends_follow_daylight_saving_changes() {
        // Clocks go forward in Riga on 29 March 2026, so the weekend lasts
        // 71 hours.
        let weekend = assert_ok!(Weekend::of(&race(1, "2026-03-29T07:00:00Z"), &riga()));
        assert_eq!(weekend.start, utc("2026-03-26T22:00:00Z"));
        assert_eq!(weekend.end, utc("2026-03-29T21:00:00Z"));
    }

    #[test]
    fn the_season_runs_from_new_year_to_the_last_weekend() {
        let races = [
            race(2, "2026-12-06T13:00:00Z"),
            race(1, "2026-03-08T04:00:00Z"),
        ];
        let season = assert_ok!(Season::new(
            2026,
            &races,
            &riga(),
            utc("2027-01-10T00:00:00Z")
        ));

        assert_eq!(season.start, utc("2025-12-31T22:00:00Z"));
        assert_eq!(season.end, utc("2026-12-06T22:00:00Z"));
        let rounds: Vec<u32> = season
            .weekends
            .iter()
            .map(|weekend| weekend.round)
            .collect();
        assert_eq!(rounds, [1, 2]);
        assert!(season.contains(utc("2026-01-01T00:00:00Z")));
        assert!(!season.contains(utc("2025-12-31T21:59:59Z")));
        assert!(!season.contains(utc("2026-12-06T22:00:00Z")));
    }

    #[test]
    fn a_season_in_progress_ends_now() {
        let races = [
            race(1, "2026-03-08T04:00:00Z"),
            race(2, "2026-12-06T13:00:00Z"),
        ];
        let now = utc("2026-03-07T12:00:00Z");
        let season = assert_ok!(Season::new(2026, &races, &riga(), now));

        assert_eq!(season.end, now);
        let first = assert_some!(season.weekends.first());
        assert_eq!(season.weekend_at(utc("2026-03-07T11:00:00Z")), Some(0));
        assert!(!season.is_complete(first));
    }

    #[test]
    fn a_season_without_races_runs_to_the_end_of_the_year() {
        let season = assert_ok!(Season::new(
            2026,
            &[],
            &TimeZone::UTC,
            utc("2027-06-01T00:00:00Z")
        ));
        assert_eq!(season.end, utc("2027-01-01T00:00:00Z"));
    }
}
