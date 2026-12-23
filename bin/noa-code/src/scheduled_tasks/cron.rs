use std::ffi::c_int;

use crate::wall_clock::{CalendarTime, local};

#[derive(Clone, Debug)]
pub(crate) struct Cron {
    pub expression: String,
    fields: [Field; 5],
}

#[derive(Clone, Copy, Debug)]
struct Field {
    mask: u64,
    wildcard: bool,
}

impl Field {
    fn parse(field: &str, min: u8, max: u8) -> Option<Self> {
        let value = |text: &str| {
            (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.parse::<u8>().ok())
                .flatten()
        };
        let mut mask = 0;
        for part in field.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => (range, value(step).filter(|step| *step > 0)?),
                None => (part, 1),
            };
            let (first, last) = if range == "*" {
                (min, max)
            } else if let Some((first, last)) = range.split_once('-') {
                (value(first)?, value(last)?)
            } else {
                let number = value(range)?;
                (number, if part.contains('/') { max } else { number })
            };
            if first < min || last > max || first > last {
                return None;
            }
            for number in (first..=last).step_by(usize::from(step)) {
                mask |= 1 << number;
            }
        }
        Some(Self {
            mask,
            wildcard: field.starts_with('*'),
        })
    }

    fn contains(self, value: c_int) -> bool {
        self.mask & (1 << value) != 0
    }
}

impl Cron {
    pub fn parse(expression: &str) -> Result<Self, String> {
        let error = || "Expected a valid five-field cron expression.".to_owned();
        let pieces: Vec<_> = expression.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = pieces.as_slice() else {
            return Err(error());
        };
        let mut weekday = Field::parse(weekday, 0, 7).ok_or_else(error)?;
        if weekday.contains(7) {
            weekday.mask |= 1;
        }
        Ok(Self {
            expression: pieces.join(" "),
            fields: [
                Field::parse(minute, 0, 59).ok_or_else(error)?,
                Field::parse(hour, 0, 23).ok_or_else(error)?,
                Field::parse(day, 1, 31).ok_or_else(error)?,
                Field::parse(month, 1, 12).ok_or_else(error)?,
                weekday,
            ],
        })
    }

    pub fn next(&self, after: i64) -> Option<i64> {
        let mut epoch = after.div_euclid(60) * 60 + 60;
        let end = epoch + 9 * 366 * 86_400;
        while epoch < end {
            if self.matches(&local(epoch)?) {
                return Some(epoch);
            }
            epoch += 60;
        }
        None
    }

    pub(crate) fn matches(&self, clock: &CalendarTime) -> bool {
        let [minute, hour, day, month, weekday] = self.fields;
        let day_match = day.contains(clock.mday);
        let weekday_match = weekday.contains(clock.wday);
        let date_matches = if day.wildcard || weekday.wildcard {
            day_match && weekday_match
        } else {
            day_match || weekday_match
        };
        month.contains(clock.mon + 1)
            && date_matches
            && hour.contains(clock.hour)
            && minute.contains(clock.min)
    }
}

pub(super) fn minute(epoch: i64) -> Option<i32> {
    local(epoch).map(|clock| clock.min)
}

pub(super) fn daily_at(epoch: i64) -> String {
    local(epoch).map_or_else(String::new, |clock| {
        format!("{} {} * * *", clock.min, clock.hour)
    })
}

pub(super) fn one_shot(epoch: i64) -> String {
    local(epoch).map_or_else(String::new, |clock| {
        format!(
            "{} {} {} {} *",
            clock.min,
            clock.hour,
            clock.mday,
            clock.mon + 1
        )
    })
}

pub(super) fn display(epoch: i64) -> String {
    local(epoch).map_or_else(
        || epoch.to_string(),
        |clock| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                clock.year + 1900,
                clock.mon + 1,
                clock.mday,
                clock.hour,
                clock.min,
                clock.sec
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vixie_ranges_steps_lists_and_sunday_alias() {
        let cron = Cron::parse("4,15-45/15 0-23/2 1 * 7").unwrap();
        let [minute, hour, day, month, weekday] = cron.fields;
        assert_eq!(
            (0..60)
                .filter(|value| minute.contains(*value))
                .collect::<Vec<_>>(),
            [4, 15, 30, 45]
        );
        assert!(hour.contains(22));
        assert!(!hour.contains(23));
        assert!(day.contains(1));
        assert!(month.contains(12));
        assert!(weekday.contains(0));
    }

    #[test]
    fn rejects_nonstandard_or_out_of_range_fields() {
        for invalid in [
            "* * * *",
            "60 * * * *",
            "*/0 * * * *",
            "0 0 L * *",
            "0 0 * JAN MON",
        ] {
            assert!(Cron::parse(invalid).is_err(), "{invalid}");
        }
    }
}
