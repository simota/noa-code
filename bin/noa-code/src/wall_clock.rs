use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::mem::MaybeUninit;
use std::ptr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) mod zone;

pub(crate) fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// Darwin and Linux expose different locale constants in their POSIX headers.
// https://github.com/rust-lang/libc/blob/0.2.191/src/unix/bsd/apple/mod.rs
// https://github.com/rust-lang/libc/tree/0.2.191/src/unix/linux_like
#[cfg(target_os = "macos")]
const LC_TIME_MASK: c_int = 1 << 5;
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
const LC_TIME_MASK: c_int = 1 << 2;
#[cfg(all(target_os = "linux", target_env = "uclibc"))]
const LC_TIME_MASK: c_int = 1 << 3;
#[cfg(target_os = "macos")]
const T_FMT: c_int = 3;
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
const T_FMT: c_int = 0x2002a;
#[cfg(all(target_os = "linux", target_env = "uclibc"))]
const T_FMT: c_int = 0x32a;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum TimeFormat {
    #[default]
    Auto,
    TwelveHour,
    TwentyFourHour,
    Utc,
    Pattern(Box<str>),
}

pub(crate) fn utc_time(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02} UTC",
        seconds / 3_600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}

impl TimeFormat {
    pub(crate) const KEY: &str = "timeFormat";
    pub(crate) const PRESETS: [Self; 4] = [
        Self::Auto,
        Self::TwelveHour,
        Self::TwentyFourHour,
        Self::Utc,
    ];

    pub(crate) fn preset(value: &str) -> Option<Self> {
        Self::PRESETS
            .into_iter()
            .find(|preset| preset.value() == value)
    }

    pub(crate) fn parse(value: &str) -> Self {
        if value.contains('%') {
            Self::Pattern(value.into())
        } else {
            Self::preset(value).unwrap_or_default()
        }
    }

    pub(crate) fn value(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::TwelveHour => "12-hour",
            Self::TwentyFourHour => "24-hour",
            Self::Utc => "24-hour-utc",
            Self::Pattern(pattern) => pattern,
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::TwelveHour => "12-hour",
            Self::TwentyFourHour => "24-hour",
            Self::Utc => "24-hour UTC",
            Self::Pattern(_) => "Custom pattern",
        }
    }

    pub(crate) fn transcript_timestamp(&self, seconds: u64) -> Option<String> {
        self.clock(UNIX_EPOCH.checked_add(Duration::from_secs(seconds))?)
    }

    fn clock(&self, now: SystemTime) -> Option<String> {
        let epoch = i64::try_from(now.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
        let time = if *self == Self::Utc {
            calendar_time(epoch, gmtime_r)?
        } else if let Some(zone) = zone::active() {
            zoned(epoch, &zone)?
        } else {
            local(epoch)?
        };
        Some(self.format(&time))
    }

    fn format(&self, time: &CalendarTime) -> String {
        let hour24 = || format!("{:02}:{:02}", time.hour, time.min);
        match self {
            Self::TwelveHour => clock_12(time, if time.hour < 12 { "AM" } else { "PM" }),
            Self::TwentyFourHour => hour24(),
            Self::Utc => format!("{}Z", hour24()),
            Self::Auto | Self::Pattern(_) => {
                let Some(locale) = TimeLocale::system() else {
                    return hour24();
                };
                if let Self::Pattern(pattern) = self
                    && let Ok(pattern) = CString::new(pattern.as_bytes())
                    && let Some(text) = locale.format(time, &pattern)
                {
                    return text;
                }
                if locale.twelve_hour()
                    && let Some(period) = locale.format(time, c"%p")
                {
                    return clock_12(time, &period);
                }
                hour24()
            }
        }
    }
}

fn clock_12(time: &CalendarTime, period: &str) -> String {
    let hour = (time.hour + 11) % 12 + 1;
    format!("{hour}:{:02} {period}", time.min)
}

// struct tm includes the POSIX.1-2024 tm_gmtoff and tm_zone fields.
// https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/time.h.html
#[repr(C)]
pub(crate) struct CalendarTime {
    pub(crate) sec: c_int,
    pub(crate) min: c_int,
    pub(crate) hour: c_int,
    pub(crate) mday: c_int,
    pub(crate) mon: c_int,
    pub(crate) year: c_int,
    pub(crate) wday: c_int,
    yday: c_int,
    isdst: c_int,
    gmtoff: c_long,
    zone: *const c_char,
}

unsafe extern "C" {
    fn localtime_r(epoch: *const i64, result: *mut CalendarTime) -> *mut CalendarTime;
    fn gmtime_r(epoch: *const i64, result: *mut CalendarTime) -> *mut CalendarTime;
    fn newlocale(mask: c_int, name: *const c_char, base: *mut c_void) -> *mut c_void;
    fn freelocale(locale: *mut c_void);
    fn nl_langinfo_l(item: c_int, locale: *mut c_void) -> *const c_char;
    fn strftime_l(
        output: *mut c_char,
        size: usize,
        pattern: *const c_char,
        time: *const CalendarTime,
        locale: *mut c_void,
    ) -> usize;
}

struct TimeLocale(*mut c_void);

impl TimeLocale {
    fn system() -> Option<Self> {
        Self::open(c"").or_else(|| Self::open(c"C"))
    }

    fn open(name: &CStr) -> Option<Self> {
        let locale = unsafe { newlocale(LC_TIME_MASK, name.as_ptr(), ptr::null_mut()) };
        if locale.is_null() {
            None
        } else {
            Some(Self(locale))
        }
    }

    fn twelve_hour(&self) -> bool {
        let pattern = unsafe { CStr::from_ptr(nl_langinfo_l(T_FMT, self.0)) };
        pattern
            .to_bytes()
            .windows(2)
            .any(|pair| matches!(pair, b"%I" | b"%l" | b"%p" | b"%r"))
    }

    fn format(&self, time: &CalendarTime, pattern: &CStr) -> Option<String> {
        let mut buffer = [0; 512];
        let length = unsafe {
            strftime_l(
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                pattern.as_ptr(),
                time,
                self.0,
            )
        };
        let output: String = String::from_utf8_lossy(&buffer[..length])
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        (!output.trim().is_empty()).then_some(output)
    }
}

impl Drop for TimeLocale {
    fn drop(&mut self) {
        unsafe { freelocale(self.0) };
    }
}

fn calendar_time(
    epoch: i64,
    convert: unsafe extern "C" fn(*const i64, *mut CalendarTime) -> *mut CalendarTime,
) -> Option<CalendarTime> {
    let mut time = MaybeUninit::uninit();
    unsafe {
        if convert(&epoch, time.as_mut_ptr()).is_null() {
            None
        } else {
            Some(time.assume_init())
        }
    }
}

fn zoned(epoch: i64, zone: &zone::Zone) -> Option<CalendarTime> {
    let offset = zone.offset_at(epoch);
    let mut time = calendar_time(epoch.checked_add(i64::from(offset))?, gmtime_r)?;
    time.gmtoff = c_long::from(offset);
    time.zone = ptr::null();
    Some(time)
}

pub(crate) fn local(epoch: i64) -> Option<CalendarTime> {
    calendar_time(epoch, localtime_r)
}

pub(crate) fn unix_millis() -> Option<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

pub(crate) fn turn_summary(
    elapsed: Duration,
    finished: Option<SystemTime>,
    format: &TimeFormat,
) -> String {
    let duration = crate::activity::duration(elapsed.as_secs());
    match finished.and_then(|finished| format.clock(finished)) {
        Some(clock) => format!("{duration} elapsed · done {clock}"),
        None => format!("{duration} elapsed"),
    }
}

pub(crate) fn utc_timestamp(now: SystemTime) -> Option<String> {
    let since_epoch = now.duration_since(UNIX_EPOCH).ok()?;
    let clock = calendar_time(i64::try_from(since_epoch.as_secs()).ok()?, gmtime_r)?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        clock.year + 1900,
        clock.mon + 1,
        clock.mday,
        clock.hour,
        clock.min,
        clock.sec,
        since_epoch.subsec_millis(),
    ))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn timestamps_use_utc_with_padded_milliseconds() {
        let leap_day = UNIX_EPOCH + Duration::new(951_782_400, 9_500_000);
        assert_eq!(
            utc_timestamp(leap_day).as_deref(),
            Some("2000-02-29T00:00:00.009Z")
        );
    }

    #[test]
    fn turn_clock_formats_a_fixed_time_with_presets_and_custom_directives() {
        let epoch = 951_829_500;
        let instant = UNIX_EPOCH + Duration::from_secs(epoch);
        let clock = calendar_time(i64::try_from(epoch).unwrap(), gmtime_r).unwrap();
        assert_eq!(TimeFormat::TwelveHour.format(&clock), "1:05 PM");
        assert_eq!(TimeFormat::TwentyFourHour.format(&clock), "13:05");
        assert_eq!(TimeFormat::Utc.clock(instant).as_deref(), Some("13:05Z"));
        let seconds = instant.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(
            TimeFormat::Auto.transcript_timestamp(seconds),
            TimeFormat::Auto.clock(instant)
        );
        assert!(utc_time(seconds).starts_with("13:05:"));
        assert_eq!(
            TimeFormat::parse("%Y-%m-%d %H:%M%n").format(&clock),
            "2000-02-29 13:05"
        );
        assert_eq!(TimeFormat::parse("unknown"), TimeFormat::Auto);
        let tokyo = zoned(
            i64::try_from(epoch).unwrap(),
            &zone::Zone::fixed("JST-9").unwrap(),
        )
        .unwrap();
        assert_eq!(TimeFormat::TwentyFourHour.format(&tokyo), "22:05");
        assert_eq!(TimeFormat::TwelveHour.format(&tokyo), "10:05 PM");
        assert_eq!(TimeFormat::preset("%H:%M"), None);
    }
}
