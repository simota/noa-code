use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

static ACTIVE: RwLock<Option<Arc<Zone>>> = RwLock::new(None);

#[derive(Debug, PartialEq)]
pub(crate) struct Zone {
    transitions: Vec<(i64, i32)>,
    initial: i32,
    rule: Option<Rule>,
}

#[derive(Debug, PartialEq)]
struct Rule {
    standard: i32,
    daylight: Option<Daylight>,
}

#[derive(Debug, PartialEq)]
struct Daylight {
    offset: i32,
    start: (Day, i64),
    end: (Day, i64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Day {
    Julian(u16),
    Ordinal(u16),
    Month { month: u8, week: u8, weekday: u8 },
}

pub(crate) fn activate(name: Option<&str>) {
    let zone = name.and_then(Zone::load).map(Arc::new);
    *ACTIVE.write().expect("time zone") = zone;
}

pub(crate) fn active() -> Option<Arc<Zone>> {
    ACTIVE.read().expect("time zone").clone()
}

impl Zone {
    pub(crate) fn load(name: &str) -> Option<Self> {
        let relative = Path::new(name);
        if name.is_empty()
            || !relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return None;
        }
        let directories = std::env::var_os("TZDIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .into_iter()
            .chain(
                [
                    "/usr/share/zoneinfo",
                    "/usr/lib/zoneinfo",
                    "/usr/share/lib/zoneinfo",
                ]
                .map(PathBuf::from),
            );
        directories
            .filter_map(|directory| std::fs::read(directory.join(relative)).ok())
            .find_map(|bytes| Self::parse(&bytes))
    }

    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let header = Header::read(bytes)?;
        let (header, body, wide) = if header.version >= b'2' {
            let rest = bytes.get(44 + header.body_len(4)..)?;
            (Header::read(rest)?, &rest[44..], true)
        } else {
            (header, &bytes[44..], false)
        };
        let width = if wide { 8 } else { 4 };
        let times = body.get(..header.transitions * width)?;
        let indices = body.get(times.len()..times.len() + header.transitions)?;
        let types_at = times.len() + indices.len();
        let types = body.get(types_at..types_at + header.types * 6)?;
        let offset = |index: usize| -> Option<i32> {
            let entry = types.get(index * 6..index * 6 + 4)?;
            Some(i32::from_be_bytes(entry.try_into().ok()?))
        };
        let mut transitions = Vec::with_capacity(header.transitions);
        for (index, &kind) in indices.iter().enumerate() {
            let raw = &times[index * width..(index + 1) * width];
            let at = if wide {
                i64::from_be_bytes(raw.try_into().ok()?)
            } else {
                i64::from(i32::from_be_bytes(raw.try_into().ok()?))
            };
            transitions.push((at, offset(usize::from(kind))?));
        }
        let rule = if wide {
            let footer = body.get(header.body_len(8)..)?;
            let footer = std::str::from_utf8(footer).ok()?;
            footer
                .strip_prefix('\n')
                .and_then(|text| text.split('\n').next())
                .filter(|text| !text.is_empty())
                .and_then(Rule::parse)
        } else {
            None
        };
        Some(Self {
            transitions,
            initial: offset(0)?,
            rule,
        })
    }

    #[cfg(test)]
    pub(crate) fn fixed(rule: &str) -> Option<Self> {
        Some(Self {
            transitions: Vec::new(),
            initial: 0,
            rule: Some(Rule::parse(rule)?),
        })
    }

    pub(crate) fn offset_at(&self, epoch: i64) -> i32 {
        if let Some(rule) = &self.rule
            && self.transitions.last().is_none_or(|&(at, _)| epoch >= at)
        {
            return rule.offset_at(epoch);
        }
        let passed = self.transitions.partition_point(|&(at, _)| at <= epoch);
        passed
            .checked_sub(1)
            .map_or(self.initial, |index| self.transitions[index].1)
    }
}

struct Header {
    version: u8,
    utc_flags: usize,
    standard_flags: usize,
    leaps: usize,
    transitions: usize,
    types: usize,
    characters: usize,
}

impl Header {
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.get(..4)? != b"TZif" {
            return None;
        }
        let count = |index: usize| -> Option<usize> {
            let at = 20 + index * 4;
            usize::try_from(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?)).ok()
        };
        Some(Self {
            version: *bytes.get(4)?,
            utc_flags: count(0)?,
            standard_flags: count(1)?,
            leaps: count(2)?,
            transitions: count(3)?,
            types: count(4)?,
            characters: count(5)?,
        })
    }

    fn body_len(&self, width: usize) -> usize {
        self.transitions * (width + 1)
            + self.types * 6
            + self.characters
            + self.leaps * (width + 4)
            + self.standard_flags
            + self.utc_flags
    }
}

impl Rule {
    fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        name(&mut rest)?;
        let standard = -clock(&mut rest)?;
        if rest.is_empty() {
            return Some(Self {
                standard,
                daylight: None,
            });
        }
        name(&mut rest)?;
        let offset = if rest.starts_with(',') {
            standard + 3_600
        } else {
            -clock(&mut rest)?
        };
        let rest = rest.strip_prefix(',')?;
        let (start, end) = rest.split_once(',')?;
        Some(Self {
            standard,
            daylight: Some(Daylight {
                offset,
                start: transition(start)?,
                end: transition(end)?,
            }),
        })
    }

    fn offset_at(&self, epoch: i64) -> i32 {
        let Some(daylight) = &self.daylight else {
            return self.standard;
        };
        let year = civil_from_days((epoch + i64::from(self.standard)).div_euclid(86_400)).0;
        let start =
            daylight.start.0.epoch_day(year) * 86_400 + daylight.start.1 - i64::from(self.standard);
        let end =
            daylight.end.0.epoch_day(year) * 86_400 + daylight.end.1 - i64::from(daylight.offset);
        let in_daylight = if start < end {
            start <= epoch && epoch < end
        } else {
            !(end <= epoch && epoch < start)
        };
        if in_daylight {
            daylight.offset
        } else {
            self.standard
        }
    }
}

fn name(rest: &mut &str) -> Option<()> {
    let length = if let Some(quoted) = rest.strip_prefix('<') {
        quoted.find('>')? + 2
    } else {
        rest.find(|ch: char| !ch.is_ascii_alphabetic())
            .unwrap_or(rest.len())
    };
    (length >= 3).then(|| *rest = &rest[length..])
}

fn clock(rest: &mut &str) -> Option<i32> {
    let sign = match rest.as_bytes().first() {
        Some(b'-') => -1,
        _ => 1,
    };
    let text = rest.trim_start_matches(['+', '-']);
    let length = text
        .find(|ch: char| !ch.is_ascii_digit() && ch != ':')
        .unwrap_or(text.len());
    let mut parts = text[..length].split(':');
    let hours: i32 = parts.next()?.parse().ok()?;
    let minutes: i32 = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    let seconds: i32 = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    *rest = &text[length..];
    Some(sign * (hours * 3_600 + minutes * 60 + seconds))
}

fn transition(text: &str) -> Option<(Day, i64)> {
    let (day, time) = text.split_once('/').unwrap_or((text, "2"));
    let mut time_text = time;
    let time = i64::from(clock(&mut time_text)?);
    let day = if let Some(julian) = day.strip_prefix('J') {
        Day::Julian(julian.parse().ok().filter(|day| (1..=365).contains(day))?)
    } else if let Some(month) = day.strip_prefix('M') {
        let mut fields = month.split('.').map(|field| field.parse::<u8>().ok());
        let (month, week, weekday) = (fields.next()??, fields.next()??, fields.next()??);
        ((1..=12).contains(&month) && (1..=5).contains(&week) && weekday <= 6).then_some(
            Day::Month {
                month,
                week,
                weekday,
            },
        )?
    } else {
        Day::Ordinal(day.parse().ok().filter(|day| *day <= 365)?)
    };
    Some((day, time))
}

impl Day {
    fn epoch_day(self, year: i64) -> i64 {
        let january = days_from_civil(year, 1, 1);
        match self {
            Self::Ordinal(day) => january + i64::from(day),
            Self::Julian(day) => {
                let leap_shift = i64::from(leap(year) && day >= 60);
                january + i64::from(day) - 1 + leap_shift
            }
            Self::Month {
                month,
                week,
                weekday,
            } => {
                let first = days_from_civil(year, month, 1);
                let first_weekday = (first + 4).rem_euclid(7);
                let mut day = first + (i64::from(weekday) - first_weekday).rem_euclid(7);
                day += i64::from(week - 1) * 7;
                let next_month = if month == 12 {
                    days_from_civil(year + 1, 1, 1)
                } else {
                    days_from_civil(year, month + 1, 1)
                };
                while day >= next_month {
                    day -= 7;
                }
                day
            }
        }
    }
}

fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_from_civil(year: i64, month: u8, day: u8) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted + 2) / 5 + 1) as u8;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    } as u8;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tzif(transitions: &[(i64, u8)], offsets: &[i32], footer: &str) -> Vec<u8> {
        let header = |version: u8| {
            let mut bytes = b"TZif".to_vec();
            bytes.push(version);
            bytes.extend([0; 15]);
            for count in [0, 0, 0, transitions.len(), offsets.len(), 4] {
                bytes.extend(u32::try_from(count).unwrap().to_be_bytes());
            }
            bytes
        };
        let body = |wide: bool| {
            let mut bytes = Vec::new();
            for &(at, _) in transitions {
                if wide {
                    bytes.extend(at.to_be_bytes());
                } else {
                    bytes.extend(i32::try_from(at).unwrap().to_be_bytes());
                }
            }
            bytes.extend(transitions.iter().map(|&(_, kind)| kind));
            for &offset in offsets {
                bytes.extend(offset.to_be_bytes());
                bytes.extend([0, 0]);
            }
            bytes.extend(b"ABC\0");
            bytes
        };
        let mut bytes = header(b'2');
        bytes.extend(body(false));
        bytes.extend(header(b'2'));
        bytes.extend(body(true));
        bytes.extend(format!("\n{footer}\n").bytes());
        bytes
    }

    #[test]
    fn tzif_transitions_pick_the_offset_in_force_and_the_footer_rule_after_them() {
        let zone = Zone::parse(&tzif(
            &[(1_000, 1), (2_000, 0)],
            &[3_600, 7_200],
            "EST5EDT,M3.2.0,M11.1.0",
        ))
        .unwrap();
        assert_eq!(zone.offset_at(0), 3_600);
        assert_eq!(zone.offset_at(1_500), 7_200);
        assert_eq!(zone.offset_at(1_999), 7_200);
        let january_2026 = days_from_civil(2026, 1, 15) * 86_400;
        let july_2026 = days_from_civil(2026, 7, 15) * 86_400;
        assert_eq!(zone.offset_at(january_2026), -5 * 3_600);
        assert_eq!(zone.offset_at(july_2026), -4 * 3_600);
    }

    #[test]
    fn posix_rules_switch_at_local_wall_time_including_negative_daylight_saving() {
        let new_york = Rule::parse("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let switch = days_from_civil(2026, 3, 8) * 86_400 + 2 * 3_600 + 5 * 3_600;
        assert_eq!(new_york.offset_at(switch - 1), -5 * 3_600);
        assert_eq!(new_york.offset_at(switch), -4 * 3_600);

        let dublin = Rule::parse("IST-1GMT0,M10.5.0,M3.5.0/1").unwrap();
        assert_eq!(dublin.offset_at(days_from_civil(2026, 1, 10) * 86_400), 0);
        assert_eq!(
            dublin.offset_at(days_from_civil(2026, 7, 10) * 86_400),
            3_600
        );

        let fixed = Rule::parse("<+0530>-5:30").unwrap();
        assert_eq!(fixed.offset_at(0), 5 * 3_600 + 30 * 60);
        assert_eq!(Rule::parse("X5"), None);
    }

    #[test]
    fn zone_names_cannot_leave_the_zoneinfo_directory() {
        assert_eq!(Zone::load("../etc/passwd"), None);
        assert_eq!(Zone::load("/etc/localtime"), None);
        assert_eq!(Zone::load(""), None);
    }

    #[test]
    fn civil_dates_round_trip_through_epoch_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 2, 29), 11_016);
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }
}
