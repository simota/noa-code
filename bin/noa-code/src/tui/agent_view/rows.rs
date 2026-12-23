use super::*;

pub(super) struct Row {
    pub(super) data: Value,
    pub(super) activity: Option<jobs::AgentViewActivity>,
    pub(super) pinned: bool,
    pub(super) group: Group,
}

impl Row {
    pub(super) fn field(&self, name: &str) -> &str {
        self.data[name].as_str().unwrap_or_default()
    }

    pub(super) fn id(&self) -> &str {
        self.field("sessionId")
    }

    pub(super) fn directory(&self) -> &Path {
        Path::new(self.field("cwd"))
    }

    pub(super) fn in_scope(&self, cwd: Option<&Path>) -> bool {
        cwd.is_none_or(|cwd| self.directory() == cwd)
    }

    pub(super) fn state(&self) -> (&str, Color) {
        match (self.field("state"), self.field("status")) {
            ("blocked", _) => ("Needs input", Color::Yellow),
            ("working", "idle") => ("Idle", Color::Grey),
            ("working", _) => ("Running", Color::Cyan),
            ("done", _) => ("Completed", Color::Green),
            ("failed", _) => ("Failed", Color::Red),
            _ => ("Stopped", Color::Grey),
        }
    }

    pub(super) fn title(&self) -> &str {
        self.data["name"]
            .as_str()
            .unwrap_or_else(|| self.field("cwd"))
    }

    pub(super) fn matches(&self, filters: &Filters<'_>) -> bool {
        let terms = match filters {
            Filters::Terms(terms) => terms,
            Filters::Link(query) => {
                return self.field("kind") != "shell" && jobs::link_matches(self.id(), query);
            }
        };
        terms.iter().all(|(field, value)| match *field {
            "a" => self.activity.is_some() && jobs::main_agent_matches(self.id(), value),
            "n" => {
                self.title().to_lowercase().contains(value)
                    || self.field("kind") != "shell"
                        && jobs::first_prompt_contains(self.id(), value)
            }
            "s" => {
                self.field("state") == value
                    || self.field("status") == value
                    || self.state().0.to_lowercase() == *value
                    || value == "pinned" && self.pinned
                    || matches!(value.as_str(), "ready" | "ready-for-review")
                        && self
                            .activity
                            .as_ref()
                            .is_some_and(jobs::AgentViewActivity::needs_review)
            }
            "o" => jobs::preview(self.id())
                .is_ok_and(|output| !output.is_empty() && output.to_lowercase().contains(value)),
            _ => false,
        })
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Group {
    Pinned,
    ReadyForReview,
    NeedsInput,
    Working,
    Completed,
    Directory(PathBuf),
}

impl Group {
    pub(super) fn of(
        data: &Value,
        activity: Option<&jobs::AgentViewActivity>,
        directories: bool,
        pinned: bool,
    ) -> Self {
        if directories {
            return Self::Directory(PathBuf::from(data["cwd"].as_str().unwrap_or_default()));
        }
        if pinned {
            return Self::Pinned;
        }
        match data["state"].as_str() {
            Some("blocked") => Self::NeedsInput,
            _ if activity.is_some_and(jobs::AgentViewActivity::needs_review) => {
                Self::ReadyForReview
            }
            Some("working") => Self::Working,
            _ => Self::Completed,
        }
    }

    pub(super) fn title(&self) -> Cow<'_, str> {
        match self {
            Self::Pinned => "Pinned".into(),
            Self::NeedsInput => "Needs input".into(),
            Self::ReadyForReview => "Ready for review".into(),
            Self::Working => "Working".into(),
            Self::Completed => "Completed".into(),
            Self::Directory(path) => path.to_string_lossy(),
        }
    }
}

pub(super) enum Selection {
    Header(Group),
    Session(String),
}

#[derive(Clone, Copy)]
pub(super) enum Line<'a> {
    Header(&'a Group),
    Session(&'a Row),
}

impl<'a> Line<'a> {
    pub(super) fn row(self) -> Option<&'a Row> {
        match self {
            Self::Session(row) => Some(row),
            Self::Header(_) => None,
        }
    }

    pub(super) fn group(self) -> &'a Group {
        match self {
            Self::Header(group) => group,
            Self::Session(row) => &row.group,
        }
    }
}

pub(super) enum Filters<'a> {
    Terms(Vec<(&'a str, String)>),
    Link(jobs::links::Query),
}

impl Filters<'_> {
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Terms(terms) if terms.is_empty())
    }
}

pub(super) fn filters(text: &str) -> Filters<'_> {
    if let Some(query) = jobs::links::Query::parse(text) {
        return Filters::Link(query);
    }
    let terms = text
        .split_whitespace()
        .map(|term| {
            let (field, value) = term.split_once(':')?;
            matches!(field, "a" | "n" | "s" | "o").then(|| (field, value.to_lowercase()))
        })
        .collect::<Option<Vec<_>>>();
    Filters::Terms(terms.unwrap_or_default())
}

pub(super) fn rank(row: &Row) -> u8 {
    match (row.field("state"), row.field("status")) {
        ("blocked", _) => 0,
        ("working", "busy") => 1,
        ("working", _) => 2,
        _ => 3,
    }
}

pub(super) fn remove_group(
    group: &Group,
    rows: &[Row],
    scope: Option<&Path>,
    filters: &Filters<'_>,
) -> io::Result<String> {
    let members = rows
        .iter()
        .filter(|row| &row.group == group && row.in_scope(scope) && row.matches(filters))
        .map(|row| jobs::RemovalTarget::prepare(&row.data))
        .collect::<Vec<_>>();
    let count = members.len();
    let noun = if count == 1 { "session" } else { "sessions" };
    let title = format!(
        "Remove {count} {noun} from Agent View?\n{}\nSaved conversation histories will be kept.",
        safe_text(&group.title()).replace(['\r', '\n', '\t'], " "),
    );
    let confirmed = read_menu_on(
        (|| io::stderr().lock(), None),
        (&title, None),
        &[("Cancel", false), ("Remove group sessions", false)],
        false,
        0,
        false,
        MenuBindings::Confirmation,
    )?;
    if !matches!(confirmed, Some(MenuAction::Select(1, _))) {
        return Ok(String::new());
    }
    execute!(
        io::stderr(),
        Clear(ClearType::All),
        MoveTo(0, 0),
        Hide,
        Print(format!("Removing {count} {noun}…"))
    )?;
    let mut removed = 0;
    let mut refusal = None;
    for member in members {
        match member.and_then(|target| target.remove()) {
            Ok(()) => removed += 1,
            Err(error) => {
                refusal.get_or_insert(error);
            }
        }
    }
    let summary = format!("Removed {removed} of {count} {noun}.");
    Ok(match refusal {
        Some(error) => format!("{summary} {error}"),
        None => summary,
    })
}
