const CHANGELOG: &str = include_str!("../../../CHANGELOG.md");

pub(crate) struct Release<'a> {
    pub(crate) version: &'a str,
    pub(crate) notes: &'a str,
}

pub(crate) fn releases() -> Vec<Release<'static>> {
    parse(CHANGELOG)
}

fn parse(changelog: &str) -> Vec<Release<'_>> {
    changelog
        .split("\n## ")
        .skip(1)
        .map(|section| {
            let (heading, notes) = section.split_once('\n').unwrap_or((section, ""));
            Release {
                version: heading.trim(),
                notes: notes.trim(),
            }
        })
        .collect()
}

pub(crate) fn render(releases: &[Release<'_>], version: Option<&str>) -> Option<String> {
    let chosen: Vec<_> = releases
        .iter()
        .filter(|release| {
            version.is_none_or(|wanted| {
                release.version == wanted
                    || release.version.split_whitespace().next() == Some(wanted)
            })
        })
        .collect();
    (!chosen.is_empty()).then(|| {
        chosen
            .iter()
            .map(|release| format!("Version {}\n{}", release.version, release.notes))
            .collect::<Vec<_>>()
            .join("\n\n")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_sections_render_one_version_or_all_of_them() {
        let releases = parse("# Changelog\n\n## 2.0.0\n- New\n\n## 1.0.0 (old)\n- First\n");
        assert_eq!(releases.len(), 2);
        assert_eq!(
            render(&releases, Some("1.0.0")).unwrap(),
            "Version 1.0.0 (old)\n- First"
        );
        assert_eq!(
            render(&releases, None).unwrap(),
            "Version 2.0.0\n- New\n\nVersion 1.0.0 (old)\n- First"
        );
        assert!(render(&releases, Some("9.9.9")).is_none());
        assert!(
            super::releases()[0]
                .version
                .starts_with(env!("CARGO_PKG_VERSION"))
        );
    }
}
