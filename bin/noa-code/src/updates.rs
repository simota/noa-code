use std::cmp::Ordering;
use std::fmt;

use serde_json::{Map, Value};

pub(crate) const REQUIRED_MINIMUM_VERSION: &str = "requiredMinimumVersion";
pub(crate) const REQUIRED_MAXIMUM_VERSION: &str = "requiredMaximumVersion";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        let without_build = trimmed.split('+').next()?;
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_owned())),
            Some(_) => return None,
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let parse_part = |part: Option<&str>| -> Option<u64> {
            let part = part?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        };
        let major = parse_part(parts.next())?;
        let minor = parse_part(parts.next())?;
        let patch = parse_part(parts.next())?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub(crate) fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("valid crate version")
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(left), Some(right)) => left.cmp(right),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct VersionPolicy {
    pub required_minimum_version: Option<SemVer>,
    pub required_maximum_version: Option<SemVer>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupVersionError {
    TooOld { current: SemVer, required: SemVer },
    TooNew { current: SemVer, required: SemVer },
}

impl StartupVersionError {
    pub(crate) fn startup_failure_reason(&self) -> &'static str {
        "cli_version_too_old"
    }
}

impl fmt::Display for StartupVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooOld { current, required } => write!(
                f,
                "noa-code {current} is below the required minimum version {required} configured by your organization."
            ),
            Self::TooNew { current, required } => write!(
                f,
                "noa-code {current} is newer than the required maximum version {required} configured by your organization."
            ),
        }
    }
}

impl VersionPolicy {
    pub(crate) fn from_managed_layers(managed: &[Map<String, Value>]) -> Self {
        let required_minimum_version = managed.iter().rev().find_map(|layer| {
            layer
                .get(REQUIRED_MINIMUM_VERSION)?
                .as_str()
                .and_then(SemVer::parse)
        });
        let required_maximum_version = managed.iter().rev().find_map(|layer| {
            layer
                .get(REQUIRED_MAXIMUM_VERSION)?
                .as_str()
                .and_then(SemVer::parse)
        });
        Self {
            required_minimum_version,
            required_maximum_version,
        }
    }

    pub(crate) fn check_startup(&self, current: &SemVer) -> Result<(), StartupVersionError> {
        if let Some(min) = &self.required_minimum_version
            && current < min
        {
            return Err(StartupVersionError::TooOld {
                current: current.clone(),
                required: min.clone(),
            });
        }
        if let Some(max) = &self.required_maximum_version
            && current > max
        {
            return Err(StartupVersionError::TooNew {
                current: current.clone(),
                required: max.clone(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use noa_code_agent::InstructionSources;
    use serde_json::json;

    use super::*;
    use crate::settings::Settings;

    #[test]
    fn semver_ordering_and_validation() {
        assert_eq!(SemVer::current().to_string(), env!("CARGO_PKG_VERSION"));
        assert_eq!(SemVer::parse("2.1.150").unwrap().to_string(), "2.1.150");
        assert!(SemVer::parse("2.1.150").unwrap() > SemVer::parse("2.1.149").unwrap());
        assert!(SemVer::parse("2.1.150").unwrap() > SemVer::parse("2.1.150-beta.1").unwrap());
        assert!(SemVer::parse("not-a-version").is_none());
        assert!(SemVer::parse("2.1").is_none());
    }

    #[test]
    fn required_min_and_max_version_apply_from_managed_settings_only() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let user = cwd.join("user");
        let managed = cwd.join("managed");
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(&managed).unwrap();
        fs::write(
            user.join("settings.json"),
            r#"{"requiredMinimumVersion":"99.0.0","requiredMaximumVersion":"0.0.1"}"#,
        )
        .unwrap();

        let unmanaged =
            Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
                .unwrap();
        assert!(
            unmanaged
                .version_policy()
                .required_minimum_version
                .is_none()
        );
        assert!(
            unmanaged
                .version_policy()
                .required_maximum_version
                .is_none()
        );
        assert!(
            unmanaged
                .version_policy()
                .check_startup(&SemVer::current())
                .is_ok()
        );

        fs::write(
            managed.join("managed-settings.json"),
            r#"{"requiredMinimumVersion":"99.0.0"}"#,
        )
        .unwrap();
        let min_enforced =
            Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
                .unwrap();
        let too_old = min_enforced
            .version_policy()
            .check_startup(&SemVer::current())
            .unwrap_err();
        assert!(matches!(too_old, StartupVersionError::TooOld { .. }));
        let too_old_msg = too_old.to_string();
        assert!(
            too_old_msg.contains(env!("CARGO_PKG_VERSION")),
            "{too_old_msg}"
        );
        assert!(too_old_msg.contains("99.0.0"), "{too_old_msg}");
        assert!(!too_old_msg.contains("noa-code update"), "{too_old_msg}");
        assert!(!too_old_msg.contains("noa-code install"), "{too_old_msg}");

        fs::write(
            managed.join("managed-settings.json"),
            r#"{"requiredMaximumVersion":"0.0.1"}"#,
        )
        .unwrap();
        let max_enforced =
            Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
                .unwrap();
        let too_new = max_enforced
            .version_policy()
            .check_startup(&SemVer::current())
            .unwrap_err();
        assert!(matches!(too_new, StartupVersionError::TooNew { .. }));
        let too_new_msg = too_new.to_string();
        assert!(
            too_new_msg.contains(env!("CARGO_PKG_VERSION")),
            "{too_new_msg}"
        );
        assert!(too_new_msg.contains("0.0.1"), "{too_new_msg}");
        assert!(!too_new_msg.contains("noa-code update"), "{too_new_msg}");
        assert!(!too_new_msg.contains("noa-code install"), "{too_new_msg}");

        let exact = VersionPolicy::from_managed_layers(&[json!({
            "requiredMinimumVersion": env!("CARGO_PKG_VERSION"),
            "requiredMaximumVersion": env!("CARGO_PKG_VERSION")
        })
        .as_object()
        .unwrap()
        .clone()]);
        assert!(exact.check_startup(&SemVer::current()).is_ok());
    }
}
