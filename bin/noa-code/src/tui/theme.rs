use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crossterm::style::Color;
use noa_code_tools::{LocalPlugin, PermissionRules};
use serde_json::{Map, Value};

use super::{
    clip_with_ellipsis, label_in_color, safe_line, safe_text, split_command, styled_label,
};
use crate::settings;

mod edit;
mod watch;

const PRESETS: [(&str, &str); 7] = [
    ("auto", "Auto (match terminal)"),
    ("dark", "Dark"),
    ("light", "Light"),
    ("dark-daltonized", "Dark (colorblind-friendly)"),
    ("light-daltonized", "Light (colorblind-friendly)"),
    ("dark-ansi", "Dark (ANSI colors)"),
    ("light-ansi", "Light (ANSI colors)"),
];

static ACTIVE: RwLock<Active> = RwLock::new(Active {
    palette: Palette::DARK,
    watching: false,
    automatic: false,
    terminal_light: None,
    revision: 0,
});

struct Active {
    palette: Palette,
    watching: bool,
    automatic: bool,
    terminal_light: Option<bool>,
    revision: u64,
}

impl Active {
    fn set_palette(&mut self, palette: Palette) {
        if self.palette != palette {
            self.palette = palette;
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Palette {
    brand: Color,
    text: Color,
    inactive: Color,
    subtle: Color,
    suggestion: Color,
    border: Color,
    warning: Color,
    error: Color,
    success: Color,
    accent: Color,
    overrides: [Option<Color>; Token::NAMES.len()],
}

#[derive(Clone, Copy)]
pub(super) enum Token {
    Permission,
    PlanMode,
    AutoAccept,
    BashBorder,
    FastMode,
    DiffAdded,
    DiffRemoved,
    DiffAddedWord,
    DiffRemovedWord,
    DiffAddedDimmed,
    DiffRemovedDimmed,
    UserMessageBackground,
    BashMessageBackgroundColor,
    SelectionBg,
    ComposerSidebarBackground,
    UserMessageBackgroundHover,
}

impl Token {
    const NAMES: [&str; 16] = [
        "permission",
        "planMode",
        "autoAccept",
        "bashBorder",
        "fastMode",
        "diffAdded",
        "diffRemoved",
        "diffAddedWord",
        "diffRemovedWord",
        "diffAddedDimmed",
        "diffRemovedDimmed",
        "userMessageBackground",
        "bashMessageBackgroundColor",
        "selectionBg",
        "composerSidebarBackground",
        "userMessageBackgroundHover",
    ];
}

impl Palette {
    const DARK: Self = Self {
        brand: Color::Cyan,
        text: Color::White,
        inactive: Color::Grey,
        subtle: Color::DarkGrey,
        suggestion: Color::Blue,
        border: Color::DarkCyan,
        warning: Color::Yellow,
        error: Color::Red,
        success: Color::Green,
        accent: Color::Magenta,
        overrides: [None; Token::NAMES.len()],
    };

    fn preset(name: &str) -> Self {
        let light = name.starts_with("light") || (name == "auto" && light_terminal());
        let mut palette = if light {
            Self {
                brand: Color::DarkCyan,
                text: Color::Black,
                inactive: Color::DarkGrey,
                subtle: Color::Grey,
                suggestion: Color::DarkBlue,
                border: Color::DarkCyan,
                warning: Color::DarkYellow,
                error: Color::DarkRed,
                success: Color::DarkGreen,
                accent: Color::DarkMagenta,
                ..Self::DARK
            }
        } else {
            Self::DARK
        };
        if name.ends_with("-daltonized") {
            palette.success = if light { Color::DarkBlue } else { Color::Blue };
            palette.error = if light {
                Color::DarkYellow
            } else {
                Color::AnsiValue(208)
            };
        } else if name == "dark-ansi" {
            palette.brand = Color::Blue;
            palette.suggestion = Color::Cyan;
        } else if name == "light-ansi" {
            palette.brand = Color::DarkBlue;
            palette.suggestion = Color::DarkCyan;
        }
        palette
    }

    fn custom(contents: &Map<String, Value>) -> Self {
        let mut palette = Self::preset(base(contents.get("base").and_then(Value::as_str)));
        let parse = |token: &str| {
            contents
                .get("overrides")?
                .get(token)?
                .as_str()
                .and_then(parse_color)
        };
        for (token, field) in palette.tokens() {
            if let Some(value) = parse(token) {
                *field = value;
            }
        }
        palette.overrides = Token::NAMES.map(parse);
        palette
    }

    fn tokens(&mut self) -> [(&'static str, &mut Color); 10] {
        [
            ("claude", &mut self.brand),
            ("text", &mut self.text),
            ("inactive", &mut self.inactive),
            ("subtle", &mut self.subtle),
            ("suggestion", &mut self.suggestion),
            ("promptBorder", &mut self.border),
            ("warning", &mut self.warning),
            ("error", &mut self.error),
            ("success", &mut self.success),
            ("remember", &mut self.accent),
        ]
    }

    fn label(self, original: Color) -> Color {
        match original {
            Color::Cyan => self.brand,
            Color::White => self.text,
            Color::Grey => self.inactive,
            Color::DarkGrey => self.subtle,
            Color::Blue => self.suggestion,
            Color::DarkCyan => self.border,
            Color::Yellow => self.warning,
            Color::Red => self.error,
            Color::Green => self.success,
            Color::Magenta => self.accent,
            _ => original,
        }
    }

    fn custom_color(self, token: Token) -> Option<Color> {
        self.overrides[token as usize]
    }
}

fn base(key: Option<&str>) -> &str {
    key.filter(|key| PRESETS[1..].iter().any(|(preset, _)| preset == key))
        .unwrap_or("dark")
}

fn light_terminal() -> bool {
    ACTIVE
        .read()
        .expect("terminal theme")
        .terminal_light
        .unwrap_or_else(environment_light)
}

fn environment_light() -> bool {
    std::env::var("COLORFGBG")
        .ok()
        .and_then(|value| value.rsplit(';').next()?.trim().parse::<u8>().ok())
        .is_some_and(|color| matches!(color, 7 | 9..=15 | 244..=255))
}

pub(super) fn terminal_background(light: bool) {
    let mut active = ACTIVE.write().expect("terminal theme");
    active.terminal_light = Some(light);
    if active.automatic {
        active.set_palette(Palette::preset(if light { "light" } else { "dark" }));
    }
}

pub(super) fn color(original: Color) -> Color {
    terminal_depth(
        ACTIVE
            .read()
            .expect("terminal theme")
            .palette
            .label(original),
    )
}

pub(super) fn custom_color(token: Token) -> Option<Color> {
    ACTIVE
        .read()
        .expect("terminal theme")
        .palette
        .custom_color(token)
        .map(terminal_depth)
}

fn terminal_depth(color: Color) -> Color {
    let tmux = super::in_tmux();
    clamp_depth(
        color,
        tmux && !super::terminal_options::options().tmux_truecolor,
    )
}

fn clamp_depth(color: Color, clamp: bool) -> Color {
    let Color::Rgb { r, g, b } = color else {
        return color;
    };
    if !clamp {
        return color;
    }
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let nearest = |channel: u8| {
        (0..LEVELS.len())
            .min_by_key(|&index| LEVELS[index].abs_diff(channel))
            .expect("cube levels")
    };
    let (red, green, blue) = (nearest(r), nearest(g), nearest(b));
    let distance = |(x, y, z): (u8, u8, u8)| {
        [(x, r), (y, g), (z, b)]
            .into_iter()
            .map(|(level, channel)| u32::from(level.abs_diff(channel)).pow(2))
            .sum::<u32>()
    };
    let cube = (LEVELS[red], LEVELS[green], LEVELS[blue]);
    let average = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
    let gray_index = (average.saturating_sub(3) / 10).min(23) as u8;
    let gray = 8 + 10 * gray_index;
    if distance((gray, gray, gray)) < distance(cube) {
        Color::AnsiValue(232 + gray_index)
    } else {
        Color::AnsiValue((16 + 36 * red + 6 * green + blue) as u8)
    }
}

pub(super) fn message_background(shell: bool) -> Option<Color> {
    custom_color(if shell {
        Token::BashMessageBackgroundColor
    } else {
        Token::UserMessageBackground
    })
}

pub(super) fn permission_mode_token(mode: &str) -> Option<Token> {
    match mode {
        "plan" => Some(Token::PlanMode),
        "acceptEdits" => Some(Token::AutoAccept),
        _ => None,
    }
}

pub(super) fn palette_revision() -> u64 {
    ACTIVE.read().expect("terminal theme").revision
}

pub(super) fn revision() -> Option<u64> {
    let active = ACTIVE.read().expect("terminal theme");
    (active.watching || active.automatic).then_some(active.revision)
}

pub(super) fn parse_color(value: &str) -> Option<Color> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#').filter(|hex| hex.is_ascii()) {
        let parse = |s| u8::from_str_radix(s, 16).ok();
        let (r, g, b) = match hex.len() {
            3 => (
                parse(&hex[..1])? * 17,
                parse(&hex[1..2])? * 17,
                parse(&hex[2..])? * 17,
            ),
            6 => (parse(&hex[..2])?, parse(&hex[2..4])?, parse(&hex[4..])?),
            _ => return None,
        };
        return Some(Color::Rgb { r, g, b });
    }
    if let Some(rgb) = value
        .strip_prefix("rgb(")
        .and_then(|value| value.strip_suffix(')'))
    {
        let mut channels = rgb
            .split(',')
            .map(|channel| channel.trim().parse::<u8>().ok());
        let (r, g, b) = (channels.next()??, channels.next()??, channels.next()??);
        return channels.next().is_none().then_some(Color::Rgb { r, g, b });
    }
    if let Some(index) = value
        .strip_prefix("ansi256(")
        .and_then(|value| value.strip_suffix(')'))
    {
        return index.trim().parse().ok().map(Color::AnsiValue);
    }
    Some(match value.strip_prefix("ansi:")? {
        "black" => Color::Black,
        "red" => Color::DarkRed,
        "green" => Color::DarkGreen,
        "yellow" => Color::DarkYellow,
        "blue" => Color::DarkBlue,
        "magenta" => Color::DarkMagenta,
        "cyan" => Color::DarkCyan,
        "white" => Color::Grey,
        "blackBright" => Color::DarkGrey,
        "redBright" => Color::Red,
        "greenBright" => Color::Green,
        "yellowBright" => Color::Yellow,
        "blueBright" => Color::Blue,
        "magentaBright" => Color::Magenta,
        "cyanBright" => Color::Cyan,
        "whiteBright" => Color::White,
        _ => return None,
    })
}

pub(crate) fn command(input: &str) -> Option<&str> {
    let (name, argument) = split_command(input);
    (name == "/theme").then_some(argument)
}

#[derive(Clone)]
struct Theme {
    key: String,
    name: String,
    plugin: Option<String>,
    palette: Palette,
    file: Option<Arc<ThemeFile>>,
}

struct ThemeFile {
    filename: String,
    contents: Map<String, Value>,
}

impl Theme {
    fn label(&self) -> String {
        match &self.plugin {
            Some(plugin) => format!("{} · {plugin}", self.name),
            None => self.name.clone(),
        }
    }

    fn choice(&self, can_edit: bool) -> Choice {
        Choice {
            label: self.label(),
            palette: self.palette,
            editable: can_edit && self.file.is_some(),
        }
    }

    fn base(&self) -> &str {
        if self.key == "auto" && light_terminal() {
            return "light";
        }
        base(self.file.as_ref().map_or(Some(self.key.as_str()), |file| {
            file.contents.get("base").and_then(Value::as_str)
        }))
    }
}

pub(super) enum Action {
    Select(usize),
    Edit(usize),
}

pub(super) struct Choice {
    pub(super) label: String,
    pub(super) editable: bool,
    palette: Palette,
}

impl Choice {
    fn action(label: &str, palette: Palette) -> Self {
        Self {
            label: label.into(),
            palette,
            editable: false,
        }
    }

    pub(super) fn preview(&self, output: &mut impl Write, width: usize) -> io::Result<()> {
        let labels = [
            ("Accent", self.palette.brand),
            ("Text", self.palette.text),
            ("Success", self.palette.success),
            ("Warning", self.palette.warning),
            ("Error", self.palette.error),
        ];
        let backgrounds = [
            ("Added", Token::DiffAdded),
            ("Removed", Token::DiffRemoved),
            ("Added word", Token::DiffAddedWord),
            ("Removed word", Token::DiffRemovedWord),
            ("Rejected addition", Token::DiffAddedDimmed),
            ("Rejected removal", Token::DiffRemovedDimmed),
            ("User message", Token::UserMessageBackground),
            ("Hovered user message", Token::UserMessageBackgroundHover),
            ("Shell message", Token::BashMessageBackgroundColor),
            ("Selection", Token::SelectionBg),
            ("Sidebar", Token::ComposerSidebarBackground),
        ]
        .into_iter()
        .filter_map(|(label, token)| {
            let color = self.palette.custom_color(token)?;
            Some((label, self.palette.text, Some(color)))
        });
        let accents = [
            ("Permission", Token::Permission),
            ("Plan", Token::PlanMode),
            ("Accept edits", Token::AutoAccept),
            ("Shell", Token::BashBorder),
            ("Fast", Token::FastMode),
        ]
        .into_iter()
        .filter_map(|(label, token)| Some((label, self.palette.custom_color(token)?, None)));
        let samples = labels
            .into_iter()
            .map(|(label, color)| (label, color, None));
        let mut remaining = width;
        for (label, color, background) in samples.chain(backgrounds).chain(accents) {
            if remaining < label.len() {
                break;
            }
            styled_label(
                output,
                label,
                terminal_depth(color),
                background.map(terminal_depth),
            )?;
            remaining -= label.len();
            if remaining < 2 {
                break;
            }
            write!(output, "  ")?;
            remaining -= 2;
        }
        Ok(())
    }

    pub(super) fn render(
        &self,
        output: &mut impl Write,
        label: &str,
        width: usize,
    ) -> io::Result<()> {
        label_in_color(
            output,
            &clip_with_ellipsis(label, width),
            terminal_depth(self.palette.suggestion),
        )
    }
}

fn choose_theme(
    title: &str,
    choices: &[Choice],
    selected: usize,
    rich: bool,
) -> io::Result<Option<Action>> {
    if rich || super::screen_reader::enabled() {
        super::select_theme(title, choices, selected)
    } else {
        let labels: Vec<_> = choices.iter().map(|choice| choice.label.as_str()).collect();
        crate::plugin_menu(title, &labels, selected, false)
            .map(|selection| selection.map(Action::Select))
    }
}

struct State {
    selected: String,
    plugins: Vec<Theme>,
}

pub(crate) struct Themes<'a> {
    personal: Option<&'a Path>,
    rules: &'a PermissionRules,
    fixed: bool,
    state: RwLock<State>,
    watch: Option<watch::ThemeWatch>,
}

impl<'a> Themes<'a> {
    pub(crate) fn load(
        personal: Option<&'a Path>,
        plugins: &[LocalPlugin],
        (selected, fixed): (Option<&str>, bool),
        rules: &'a PermissionRules,
    ) -> Box<Self> {
        let themes = Box::new(Self {
            personal,
            rules,
            fixed,
            state: RwLock::new(State {
                selected: selected.unwrap_or("dark").into(),
                plugins: Vec::new(),
            }),
            watch: personal.map(|root| watch::ThemeWatch::start(root.to_owned(), rules.clone())),
        });
        themes.reload_plugins(plugins);
        themes
    }

    pub(crate) fn reload_plugins(&self, plugins: &[LocalPlugin]) {
        let entries = plugins
            .iter()
            .flat_map(|plugin| {
                plugin.theme_paths().iter().flat_map(|path| {
                    read_themes(path, plugin.root(), Some(plugin.name()), self.rules)
                })
            })
            .map(|theme| (theme.key.clone(), theme))
            .collect::<BTreeMap<_, _>>();
        let mut state = self.state.write().expect("themes");
        state.plugins = entries.into_values().collect();
        self.activate(&state);
    }

    fn personal(&self) -> Vec<Theme> {
        let Some(root) = self.personal.and_then(|path| path.canonicalize().ok()) else {
            return Vec::new();
        };
        read_themes(&root.join("themes"), &root, None, self.rules)
    }

    fn available(&self, state: &State) -> Vec<Theme> {
        let mut available = presets();
        available.extend(self.personal());
        available.extend(state.plugins.iter().cloned());
        available
    }

    fn activate(&self, state: &State) {
        let palette = self
            .available(state)
            .into_iter()
            .find(|theme| theme.key == state.selected)
            .map_or(Palette::DARK, |theme| theme.palette);
        self.publish(&state.selected, palette);
    }

    fn publish(&self, key: &str, palette: Palette) {
        let automatic = key == "auto" && super::terminal_events::can_query_background();
        {
            let mut active = ACTIVE.write().expect("terminal theme");
            active.watching = self.watch.as_ref().is_some_and(|watch| watch.select(key));
            active.automatic = automatic;
            let palette = match active.terminal_light.filter(|_| key == "auto") {
                Some(light) => Palette::preset(if light { "light" } else { "dark" }),
                None => palette,
            };
            active.set_palette(palette);
        }
        super::terminal_events::track_background(automatic);
    }

    pub(crate) fn active_name(&self) -> String {
        let state = self.state.read().expect("themes");
        self.available(&state)
            .into_iter()
            .find(|theme| theme.key == state.selected)
            .map_or_else(|| "Dark".into(), |theme| theme.name)
    }

    pub(crate) fn choose(&self, rich: bool) -> io::Result<Option<String>> {
        if !io::stdin().is_terminal() {
            return Ok(Some("Use /theme in an interactive terminal.".into()));
        }
        let (choices, selected) = {
            let state = self.state.read().expect("themes");
            let choices = self.available(&state);
            let selected = choices
                .iter()
                .position(|theme| theme.key == state.selected)
                .unwrap_or(1);
            (choices, selected)
        };
        let use_shortcut = rich && !super::screen_reader::enabled();
        let mut previews: Vec<_> = choices
            .iter()
            .map(|theme| theme.choice(self.personal.is_some() && use_shortcut))
            .collect();
        if self.personal.is_some() {
            previews.push(Choice::action(
                "New custom theme…",
                choices[selected].palette,
            ));
            if !use_shortcut && choices.iter().any(|theme| theme.file.is_some()) {
                previews.push(Choice::action(
                    "Edit a custom theme…",
                    choices[selected].palette,
                ));
            }
        }
        match choose_theme(
            "Theme\nEnter selects · Esc cancels",
            &previews,
            selected,
            rich,
        )? {
            Some(Action::Select(index)) if index < choices.len() => {
                Ok(Some(self.apply_choice(&choices[index])))
            }
            Some(Action::Select(index)) if index == choices.len() => {
                self.edit_theme(None, choices[selected].base(), rich)
            }
            Some(Action::Select(_)) => {
                let custom: Vec<_> = choices
                    .iter()
                    .filter(|theme| theme.file.is_some())
                    .collect();
                let previews: Vec<_> = custom.iter().map(|theme| theme.choice(false)).collect();
                match choose_theme("Edit a custom theme", &previews, 0, rich)? {
                    Some(Action::Select(index)) => {
                        self.edit_theme(Some(custom[index]), custom[index].base(), rich)
                    }
                    Some(Action::Edit(_)) => unreachable!("nested selection has no edit action"),
                    None => Ok(None),
                }
            }
            Some(Action::Edit(index)) => {
                self.edit_theme(Some(&choices[index]), choices[index].base(), rich)
            }
            None => Ok(None),
        }
    }

    pub(crate) fn select(&self, query: &str) -> String {
        let available = self.available(&self.state.read().expect("themes"));
        let theme = available.iter().find(|theme| theme.key == query);
        let mut names = available
            .iter()
            .filter(|theme| theme.name.eq_ignore_ascii_case(query));
        match theme.or_else(|| names.next().filter(|_| names.next().is_none())) {
            Some(theme) => self.apply_choice(theme),
            None => format!(
                "Theme {:?} was not found or has more than one match. Open /theme to choose.",
                safe_text(query)
            ),
        }
    }

    fn apply_choice(&self, theme: &Theme) -> String {
        if self.fixed {
            return "Theme is set by the active project, local, or launch settings.".into();
        }
        if let Some(root) = self.personal
            && let Err(error) = settings::update_settings_file(root, "settings.json", |object| {
                object.insert("theme".into(), Value::String(theme.key.clone()));
                Ok(())
            })
        {
            return format!("Cannot save theme: {}", safe_text(&error.to_string()));
        }
        let mut state = self.state.write().expect("themes");
        state.selected.clone_from(&theme.key);
        self.publish(&theme.key, theme.palette);
        format!("Theme set to {}.", theme.name)
    }
}

fn presets() -> Vec<Theme> {
    PRESETS
        .into_iter()
        .map(|(key, name)| Theme {
            key: key.into(),
            name: name.into(),
            plugin: None,
            palette: Palette::preset(key),
            file: None,
        })
        .collect()
}

fn read_themes(
    path: &Path,
    root: &Path,
    plugin: Option<&str>,
    rules: &PermissionRules,
) -> Vec<Theme> {
    let Some(resolved) = resolve_theme_path(path, root, rules) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = if resolved.is_dir() {
        fs::read_dir(resolved)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect()
    } else {
        vec![path.to_owned()]
    };
    paths.sort();
    paths
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| {
            let slug = path.file_stem()?.to_str()?;
            if slug.contains(':') || slug.chars().any(char::is_control) {
                return None;
            }
            let resolved = resolve_theme_path(&path, root, rules)?;
            let contents = read_theme_document(&resolved, root)?;
            let name = contents.get("name").and_then(Value::as_str).unwrap_or(slug);
            let name = safe_line(&super::strip_terminal_escapes(name));
            let key = match plugin {
                Some(plugin) => format!("custom:{plugin}:{slug}"),
                None => format!("custom:{slug}"),
            };
            Some(Theme {
                key,
                name,
                plugin: plugin.map(str::to_owned),
                palette: Palette::custom(&contents),
                file: Some(Arc::new(ThemeFile {
                    filename: path.file_name()?.to_str()?.to_owned(),
                    contents,
                })),
            })
        })
        .collect()
}

fn resolve_theme_path(path: &Path, root: &Path, rules: &PermissionRules) -> Option<PathBuf> {
    if !rules.permits_context_file(path) {
        return None;
    }
    let resolved = path.canonicalize().ok()?;
    (resolved.starts_with(root) && rules.permits_context_file(&resolved)).then_some(resolved)
}

fn read_theme_document(path: &Path, root: &Path) -> Option<Map<String, Value>> {
    serde_json::from_slice(&settings::read_file(path, Some(root)).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn theme_colors_parse_supported_values_and_keep_base_for_invalid_overrides() {
        assert_eq!(
            parse_color("#acf"),
            Some(Color::Rgb {
                r: 170,
                g: 204,
                b: 255
            })
        );
        assert_eq!(
            parse_color("rgb( 1, 2, 3 )"),
            Some(Color::Rgb { r: 1, g: 2, b: 3 })
        );
        assert_eq!(parse_color("ansi256(255)"), Some(Color::AnsiValue(255)));
        let orange = Color::Rgb {
            r: 255,
            g: 135,
            b: 0,
        };
        assert_eq!(clamp_depth(orange, true), Color::AnsiValue(208));
        assert_eq!(clamp_depth(orange, false), orange);
        let gray = Color::Rgb {
            r: 128,
            g: 128,
            b: 128,
        };
        assert_eq!(clamp_depth(gray, true), Color::AnsiValue(244));
        assert_eq!(clamp_depth(Color::Cyan, true), Color::Cyan);
        assert_eq!(parse_color("ansi:cyanBright"), Some(Color::Cyan));
        for value in [
            "#ééé",
            "rgb(1,2,3,4)",
            "rgb(1,2,256)",
            "ansi256(256)",
            "ansi:unknown",
        ] {
            assert_eq!(parse_color(value), None, "{value}");
        }
        let contents = json!({"base":"light","overrides":{
            "claude":"#123456","success":"ansi256(81)","error":"invalid","unknown":"#fff"
        }});
        let palette = Palette::custom(contents.as_object().unwrap());
        assert_eq!(
            palette.label(Color::Cyan),
            Color::Rgb {
                r: 18,
                g: 52,
                b: 86
            }
        );
        assert_eq!(palette.label(Color::Green), Color::AnsiValue(81));
        assert_eq!(palette.label(Color::Red), Color::DarkRed);
        assert_eq!(palette.label(Color::White), Color::Black);
    }
}
