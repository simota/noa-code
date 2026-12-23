use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::Value;
use unicode_width::UnicodeWidthStr;

pub(crate) const FORCE_TERMINAL_IMAGES: &str = "CLAUDE_CODE_FORCE_TERMINAL_IMAGES";
const PLACEHOLDER: char = '\u{10EEEE}';
const CHUNK: usize = 4096;
const FIRST_IMAGE_ID: u32 = 0x6E_0000;
// kitty graphics protocol, Unicode placeholders: rowcolumn-diacritics.txt, https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders
const DIACRITICS: &str = "\u{0305}\u{030D}\u{030E}\u{0310}\u{0312}\u{033D}\u{033E}\u{033F}\u{0346}\u{034A}\u{034B}\u{034C}\u{0350}\u{0351}\u{0352}\u{0357}\u{035B}\u{0363}\u{0364}\u{0365}\u{0366}\u{0367}\u{0368}\u{0369}\u{036A}\u{036B}\u{036C}\u{036D}\u{036E}\u{036F}\u{0483}\u{0484}\u{0485}\u{0486}\u{0487}\u{0592}\u{0593}\u{0594}\u{0595}\u{0597}\u{0598}\u{0599}\u{059C}\u{059D}\u{059E}\u{059F}\u{05A0}\u{05A1}\u{05A8}\u{05A9}\u{05AB}\u{05AC}\u{05AF}\u{05C4}\u{0610}\u{0611}\u{0612}\u{0613}\u{0614}\u{0615}\u{0616}\u{0617}\u{0657}\u{0658}\u{0659}\u{065A}\u{065B}\u{065D}\u{065E}\u{06D6}\u{06D7}\u{06D8}\u{06D9}\u{06DA}\u{06DB}\u{06DC}\u{06DF}\u{06E0}\u{06E1}\u{06E2}\u{06E4}\u{06E7}\u{06E8}\u{06EB}\u{06EC}\u{0730}\u{0732}\u{0733}\u{0735}\u{0736}\u{073A}\u{073D}\u{073F}\u{0740}\u{0741}\u{0743}\u{0745}\u{0747}\u{0749}\u{074A}\u{07EB}\u{07EC}\u{07ED}\u{07EE}\u{07EF}\u{07F0}\u{07F1}\u{07F3}\u{0816}\u{0817}\u{0818}\u{0819}\u{081B}\u{081C}\u{081D}\u{081E}\u{081F}\u{0820}\u{0821}\u{0822}\u{0823}\u{0825}\u{0826}\u{0827}\u{0829}\u{082A}\u{082B}\u{082C}\u{082D}\u{0951}\u{0953}\u{0954}\u{0F82}\u{0F83}\u{0F86}\u{0F87}\u{135D}\u{135E}\u{135F}\u{17DD}\u{193A}\u{1A17}\u{1A75}\u{1A76}\u{1A77}\u{1A78}\u{1A79}\u{1A7A}\u{1A7B}\u{1A7C}\u{1B6B}\u{1B6D}\u{1B6E}\u{1B6F}\u{1B70}\u{1B71}\u{1B72}\u{1B73}\u{1CD0}\u{1CD1}\u{1CD2}\u{1CDA}\u{1CDB}\u{1CE0}\u{1DC0}\u{1DC1}\u{1DC3}\u{1DC4}\u{1DC5}\u{1DC6}\u{1DC7}\u{1DC8}\u{1DC9}\u{1DCB}\u{1DCC}\u{1DD1}\u{1DD2}\u{1DD3}\u{1DD4}\u{1DD5}\u{1DD6}\u{1DD7}\u{1DD8}\u{1DD9}\u{1DDA}\u{1DDB}\u{1DDC}\u{1DDD}\u{1DDE}\u{1DDF}\u{1DE0}\u{1DE1}\u{1DE2}\u{1DE3}\u{1DE4}\u{1DE5}\u{1DE6}\u{1DFE}\u{20D0}\u{20D1}\u{20D4}\u{20D5}\u{20D6}\u{20D7}\u{20DB}\u{20DC}\u{20E1}\u{20E7}\u{20E9}\u{20F0}\u{2CEF}\u{2CF0}\u{2CF1}\u{2DE0}\u{2DE1}\u{2DE2}\u{2DE3}\u{2DE4}\u{2DE5}\u{2DE6}\u{2DE7}\u{2DE8}\u{2DE9}\u{2DEA}\u{2DEB}\u{2DEC}\u{2DED}\u{2DEE}\u{2DEF}\u{2DF0}\u{2DF1}\u{2DF2}\u{2DF3}\u{2DF4}\u{2DF5}\u{2DF6}\u{2DF7}\u{2DF8}\u{2DF9}\u{2DFA}\u{2DFB}\u{2DFC}\u{2DFD}\u{2DFE}\u{2DFF}\u{A66F}\u{A67C}\u{A67D}\u{A6F0}\u{A6F1}\u{A8E0}\u{A8E1}\u{A8E2}\u{A8E3}\u{A8E4}\u{A8E5}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pictures {
    Alt,
    Placeholders { tmux: bool },
}

impl Pictures {
    pub(crate) fn from_environment() -> Self {
        Self::detect(|name| std::env::var(name).ok())
    }

    pub(crate) fn detect(variable: impl Fn(&str) -> Option<String>) -> Self {
        let set = |name: &str| variable(name).is_some_and(|value| !value.is_empty());
        let tmux = set("TMUX");
        if variable(FORCE_TERMINAL_IMAGES)
            .as_deref()
            .is_some_and(crate::settings::enabled_switch)
        {
            return Self::Placeholders { tmux };
        }
        let term = variable("TERM").unwrap_or_default();
        if tmux || set("STY") || term.starts_with("screen") {
            return Self::Alt;
        }
        let program = variable("TERM_PROGRAM").unwrap_or_default();
        if term == "xterm-kitty"
            || set("KITTY_WINDOW_ID")
            || term == "xterm-ghostty"
            || program.eq_ignore_ascii_case("ghostty")
        {
            Self::Placeholders { tmux: false }
        } else {
            Self::Alt
        }
    }
}

#[derive(Default)]
pub(crate) struct Images {
    sent: HashMap<u64, u32>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Band {
    pub(crate) setup: String,
    pub(crate) rows: Vec<(String, usize)>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    dim: bool,
    bold: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    strikethrough: bool,
}

impl Style {
    fn from_props(props: &Value) -> Self {
        let flag = |name: &str| props[name] == Value::Bool(true);
        Self {
            dim: flag("dimColor"),
            bold: flag("bold") || matches!(props["weight"].as_str(), Some("semibold" | "bold")),
            italic: flag("italic"),
            underline: flag("underline"),
            inverse: flag("inverse"),
            strikethrough: flag("strikethrough"),
        }
    }

    fn open(self) -> String {
        [
            (self.bold, "1"),
            (self.dim, "2"),
            (self.italic, "3"),
            (self.underline, "4"),
            (self.inverse, "7"),
            (self.strikethrough, "9"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, code)| format!("\x1b[{code}m"))
        .collect()
    }
}

#[derive(Clone)]
enum Segment {
    Text(String, Style),
    Blank(usize),
    Picture { id: u32, row: usize, columns: usize },
}

impl Segment {
    fn width(&self) -> usize {
        match self {
            Self::Text(text, _) => text.width(),
            Self::Blank(width) => *width,
            Self::Picture { columns, .. } => *columns,
        }
    }
}

type Line = Vec<Segment>;

fn line_width(line: &Line) -> usize {
    line.iter().map(Segment::width).sum()
}

struct Painter<'a> {
    pictures: Pictures,
    images: &'a mut Images,
    setup: String,
}

pub(crate) fn render(
    trees: &[Value],
    width: usize,
    max_rows: usize,
    pictures: Pictures,
    images: &mut Images,
) -> Band {
    let mut painter = Painter {
        pictures,
        images,
        setup: String::new(),
    };
    let rows = trees
        .iter()
        .flat_map(|tree| painter.block(tree))
        .take(max_rows)
        .map(|line| paint(&line, width))
        .collect();
    Band {
        setup: painter.setup,
        rows,
    }
}

impl Painter<'_> {
    fn block(&mut self, element: &Value) -> Vec<Line> {
        match element {
            Value::String(text) => text_lines(text, Style::default()),
            Value::Number(number) => text_lines(&number.to_string(), Style::default()),
            Value::Array(children) => self.row(children, 0),
            Value::Object(_) => match element["type"].as_str() {
                Some("Text") => {
                    let mut text = String::new();
                    flatten(&element["children"], &mut text);
                    text_lines(&text, Style::from_props(&element["props"]))
                }
                Some("Box") => self.container(element),
                Some("Image") => self.picture(&element["props"]),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    fn container(&mut self, element: &Value) -> Vec<Line> {
        let props = &element["props"];
        if props["display"] == "none" {
            return Vec::new();
        }
        let children = element["children"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let gap = |name: &str| props[name].as_u64().or_else(|| props["gap"].as_u64());
        if props["flexDirection"]
            .as_str()
            .is_some_and(|direction| direction.starts_with("column"))
        {
            let gap = gap("rowGap").unwrap_or(0) as usize;
            let mut lines = Vec::new();
            for (index, child) in children.iter().enumerate() {
                if index > 0 {
                    lines.extend(std::iter::repeat_n(Vec::new(), gap));
                }
                lines.extend(self.block(child));
            }
            lines
        } else {
            self.row(children, gap("columnGap").unwrap_or(0) as usize)
        }
    }

    fn row(&mut self, children: &[Value], gap: usize) -> Vec<Line> {
        let blocks: Vec<Vec<Line>> = children
            .iter()
            .map(|child| self.block(child))
            .filter(|block| !block.is_empty())
            .collect();
        let height = blocks.iter().map(Vec::len).max().unwrap_or(0);
        (0..height)
            .map(|index| {
                let mut line = Vec::new();
                for (position, block) in blocks.iter().enumerate() {
                    if position > 0 && gap > 0 {
                        line.push(Segment::Blank(gap));
                    }
                    let width = block.iter().map(line_width).max().unwrap_or(0);
                    let part = block.get(index).cloned().unwrap_or_default();
                    let padding = width - line_width(&part);
                    line.extend(part);
                    if padding > 0 && position + 1 < blocks.len() {
                        line.push(Segment::Blank(padding));
                    }
                }
                while matches!(line.last(), Some(Segment::Blank(_))) {
                    line.pop();
                }
                line
            })
            .collect()
    }

    fn picture(&mut self, props: &Value) -> Vec<Line> {
        let alt = props["alt"].as_str().unwrap_or(" ");
        let size = |name: &str| {
            props[name]
                .as_u64()
                .filter(|size| (1..=255).contains(size))
                .map(|size| size as usize)
        };
        let source = &props["source"];
        let encoded = if let Some(png) = source["png"].as_str() {
            Some(("f=100".to_owned(), png))
        } else if let (Some(rgba), Some(width), Some(height)) = (
            source["rgba"].as_str(),
            source["width"].as_u64(),
            source["height"].as_u64(),
        ) {
            Some((format!("f=32,s={width},v={height}"), rgba))
        } else {
            None
        };
        let (Pictures::Placeholders { tmux }, Some(columns), Some(rows), Some((format, payload))) =
            (self.pictures, size("columns"), size("rows"), encoded)
        else {
            return text_lines(
                alt,
                Style {
                    dim: true,
                    ..Style::default()
                },
            );
        };
        if payload.is_empty()
            || !payload
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
        {
            return text_lines(
                alt,
                Style {
                    dim: true,
                    ..Style::default()
                },
            );
        }
        let mut hasher = DefaultHasher::new();
        (&format, columns, rows, payload).hash(&mut hasher);
        let key = hasher.finish();
        let next = FIRST_IMAGE_ID + self.images.sent.len() as u32;
        let id = *self.images.sent.entry(key).or_insert_with(|| {
            self.setup
                .push_str(&transmit(next, (columns, rows), &format, payload, tmux));
            next
        });
        (0..rows)
            .map(|row| vec![Segment::Picture { id, row, columns }])
            .collect()
    }
}

fn flatten(children: &Value, text: &mut String) {
    match children {
        Value::String(part) => text.push_str(part),
        Value::Number(number) => text.push_str(&number.to_string()),
        Value::Array(parts) => parts.iter().for_each(|part| flatten(part, text)),
        Value::Object(_) => flatten(&children["children"], text),
        _ => {}
    }
}

fn text_lines(text: &str, style: Style) -> Vec<Line> {
    super::safe_text(text)
        .split('\n')
        .map(|line| vec![Segment::Text(line.replace('\t', " "), style)])
        .collect()
}

fn transmit(
    id: u32,
    (columns, rows): (usize, usize),
    format: &str,
    payload: &str,
    tmux: bool,
) -> String {
    let chunks: Vec<&[u8]> = payload.as_bytes().chunks(CHUNK).collect();
    let mut out = String::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index + 1 < chunks.len());
        let control = if index == 0 {
            format!("a=T,U=1,q=2,i={id},c={columns},r={rows},{format},m={more}")
        } else {
            format!("q=2,m={more}")
        };
        let chunk = std::str::from_utf8(chunk).expect("base64 is ASCII");
        let command = format!("\x1b_G{control};{chunk}\x1b\\");
        if tmux {
            out.push_str(&format!(
                "\x1bPtmux;{}\x1b\\",
                command.replace('\x1b', "\x1b\x1b")
            ));
        } else {
            out.push_str(&command);
        }
    }
    out
}

fn diacritic(index: usize) -> char {
    DIACRITICS
        .chars()
        .nth(index)
        .expect("a row within the diacritics table")
}

fn paint(line: &Line, width: usize) -> (String, usize) {
    let mut out = String::new();
    let mut used = 0;
    for segment in line {
        let room = width - used;
        if room == 0 {
            break;
        }
        match segment {
            Segment::Text(text, style) => {
                let clipped = super::clip(text, room);
                let open = style.open();
                out.push_str(&open);
                out.push_str(&clipped);
                if !open.is_empty() {
                    out.push_str("\x1b[0m");
                }
                used += clipped.width();
            }
            Segment::Blank(blank) => {
                let blank = (*blank).min(room);
                out.push_str(&" ".repeat(blank));
                used += blank;
            }
            Segment::Picture { id, row, columns } => {
                let cells = (*columns).min(room);
                out.push_str(&format!(
                    "\x1b[38;2;{};{};{}m",
                    (id >> 16) & 0xFF,
                    (id >> 8) & 0xFF,
                    id & 0xFF
                ));
                out.push(PLACEHOLDER);
                out.push(diacritic(*row));
                out.push(diacritic(0));
                for _ in 1..cells {
                    out.push(PLACEHOLDER);
                }
                out.push_str("\x1b[39m");
                used += cells;
            }
        }
    }
    (out, used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn environment(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn force_terminal_images_draws_pictures_where_the_terminal_is_not_recognized() {
        let unknown = [("TERM", "xterm-256color"), ("TERM_PROGRAM", "WezTerm")];
        assert_eq!(Pictures::detect(environment(&unknown)), Pictures::Alt);
        let forced = [
            ("TERM", "xterm-256color"),
            ("TERM_PROGRAM", "WezTerm"),
            (FORCE_TERMINAL_IMAGES, "1"),
        ];
        assert_eq!(
            Pictures::detect(environment(&forced)),
            Pictures::Placeholders { tmux: false }
        );
        let off = [
            ("TERM", "xterm-kitty"),
            ("STY", "1.pts"),
            (FORCE_TERMINAL_IMAGES, "0"),
        ];
        assert_eq!(Pictures::detect(environment(&off)), Pictures::Alt);
        let tmux = [
            ("TERM", "tmux-256color"),
            ("TMUX", "/tmp/tmux-1/default,1,0"),
        ];
        assert_eq!(Pictures::detect(environment(&tmux)), Pictures::Alt);
        let forced_tmux = [
            ("TMUX", "/tmp/tmux-1/default,1,0"),
            (FORCE_TERMINAL_IMAGES, "true"),
        ];
        assert_eq!(
            Pictures::detect(environment(&forced_tmux)),
            Pictures::Placeholders { tmux: true }
        );
        for known in [
            [("TERM", "xterm-kitty"), ("TERM_PROGRAM", "")],
            [("TERM", "xterm-ghostty"), ("TERM_PROGRAM", "")],
            [("TERM", "xterm-256color"), ("TERM_PROGRAM", "ghostty")],
        ] {
            assert_eq!(
                Pictures::detect(environment(&known)),
                Pictures::Placeholders { tmux: false }
            );
        }
    }

    fn tree() -> Value {
        json!({"type":"Box","props":{"columnGap":1},"children":[
            {"type":"Image","props":{"source":{"png":"iVBORw0K"},"columns":3,"rows":2,"alt":"chart"},"image":{"plugin":"easel"}},
            {"type":"Text","props":{"bold":true},"children":["p95"]},
        ]})
    }

    #[test]
    fn an_image_draws_its_alt_text_dimmed_where_pictures_are_unavailable() {
        let band = render(&[tree()], 40, 10, Pictures::Alt, &mut Images::default());
        assert_eq!(band.setup, "");
        assert_eq!(
            band.rows,
            [("\x1b[2mchart\x1b[0m \x1b[1mp95\x1b[0m".to_owned(), 9)]
        );
    }

    #[test]
    fn an_image_draws_as_kitty_placeholders_and_is_sent_once() {
        let mut images = Images::default();
        let pictures = Pictures::Placeholders { tmux: false };
        let band = render(&[tree()], 40, 10, pictures, &mut images);
        assert_eq!(
            band.setup,
            "\x1b_Ga=T,U=1,q=2,i=7208960,c=3,r=2,f=100,m=0;iVBORw0K\x1b\\"
        );
        let cells = |row: usize| {
            format!(
                "\x1b[38;2;110;0;0m{PLACEHOLDER}{}{}{PLACEHOLDER}{PLACEHOLDER}\x1b[39m",
                diacritic(row),
                diacritic(0)
            )
        };
        assert_eq!(
            band.rows,
            [
                (format!("{} \x1b[1mp95\x1b[0m", cells(0)), 7),
                (cells(1), 3),
            ]
        );
        assert_eq!(diacritic(0), '\u{0305}');
        assert_eq!(diacritic(1), '\u{030D}');
        let again = render(&[tree()], 40, 10, pictures, &mut images);
        assert_eq!(again.setup, "");
        let wrapped = render(
            &[tree()],
            40,
            10,
            Pictures::Placeholders { tmux: true },
            &mut Images::default(),
        );
        assert_eq!(
            wrapped.setup,
            "\x1bPtmux;\x1b\x1b_Ga=T,U=1,q=2,i=7208960,c=3,r=2,f=100,m=0;iVBORw0K\x1b\x1b\\\x1b\\"
        );
    }

    #[test]
    fn a_tree_is_clipped_to_the_band() {
        let tall = json!({"type":"Box","props":{"flexDirection":"column"},"children":[
            {"type":"Text","children":["first line that is long"]},
            {"type":"Text","children":["second\u{1b}[31m"]},
            {"type":"Text","children":["third"]},
        ]});
        let band = render(&[tall], 10, 2, Pictures::Alt, &mut Images::default());
        assert_eq!(
            band.rows,
            [("first line".to_owned(), 10), ("second[31m".to_owned(), 10)]
        );
    }
}
