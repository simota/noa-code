use std::sync::OnceLock;
use std::time::Duration;

pub(crate) const PREPARK: &str = "CLAUDE_AX_PREPARK_MS";
pub(crate) const ACCESSIBILITY: &str = "CLAUDE_CODE_ACCESSIBILITY";
pub(crate) const DISABLE_VIRTUAL_SCROLL: &str = "CLAUDE_CODE_DISABLE_VIRTUAL_SCROLL";
pub(crate) const FORCE_STRIKETHROUGH: &str = "CLAUDE_CODE_FORCE_STRIKETHROUGH";
pub(crate) const TMUX_TRUECOLOR: &str = "CLAUDE_CODE_TMUX_TRUECOLOR";
pub(crate) const BS_AS_CTRL_BACKSPACE: &str = "CLAUDE_CODE_BS_AS_CTRL_BACKSPACE";
pub(crate) const HIDE_CWD: &str = "CLAUDE_CODE_HIDE_CWD";
pub(crate) const SYNTAX_HIGHLIGHT: &str = "CLAUDE_CODE_SYNTAX_HIGHLIGHT";
pub(crate) const ENVIRONMENT: [&str; 8] = [
    PREPARK,
    ACCESSIBILITY,
    DISABLE_VIRTUAL_SCROLL,
    FORCE_STRIKETHROUGH,
    TMUX_TRUECOLOR,
    BS_AS_CTRL_BACKSPACE,
    HIDE_CWD,
    SYNTAX_HIGHLIGHT,
];
const PREPARK_CAP: Duration = Duration::from_millis(5_000);

static ACTIVE: OnceLock<TerminalOptions> = OnceLock::new();

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TerminalOptions {
    pub(crate) prepark: Duration,
    pub(crate) accessibility: bool,
    pub(crate) virtual_scroll_disabled: bool,
    pub(crate) force_strikethrough: bool,
    pub(crate) strikethrough: bool,
    pub(crate) tmux_truecolor: bool,
    pub(crate) ctrl_h_deletes_word: bool,
    pub(crate) hide_cwd: bool,
    pub(crate) diff_highlighting: bool,
    pub(crate) code_highlighting: bool,
    pub(crate) emoji_completion: bool,
}

impl TerminalOptions {
    pub(crate) fn read(
        lookup: impl Fn(&str) -> Option<String>,
        highlighting_disabled: bool,
        emoji_completion: bool,
    ) -> Self {
        let on = |key| lookup(key).as_deref().map(str::trim) == Some("1");
        let prepark = lookup(PREPARK)
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or(Duration::ZERO, Duration::from_millis)
            .min(PREPARK_CAP);
        let ctrl_h_deletes_word = match lookup(BS_AS_CTRL_BACKSPACE).as_deref().map(str::trim) {
            Some("1") => true,
            Some("0") => false,
            _ => cfg!(windows),
        };
        let diff_syntax = lookup(SYNTAX_HIGHLIGHT)
            .is_none_or(|value| !value.trim().eq_ignore_ascii_case("false"));
        let detected_strikethrough = lookup("TERM_PROGRAM").is_some_and(|program| {
            matches!(
                program.as_str(),
                "iTerm.app" | "WezTerm" | "ghostty" | "vscode" | "kitty" | "Hyper"
            )
        }) || lookup("TERM").is_some_and(|term| {
            matches!(
                term.as_str(),
                "xterm-kitty" | "xterm-ghostty" | "wezterm" | "alacritty" | "foot"
            )
        });
        Self {
            prepark,
            strikethrough: on(FORCE_STRIKETHROUGH) || detected_strikethrough,
            accessibility: on(ACCESSIBILITY),
            virtual_scroll_disabled: on(DISABLE_VIRTUAL_SCROLL),
            force_strikethrough: on(FORCE_STRIKETHROUGH),
            tmux_truecolor: lookup(TMUX_TRUECOLOR).is_some_and(|value| !value.is_empty()),
            ctrl_h_deletes_word,
            hide_cwd: on(HIDE_CWD),
            diff_highlighting: diff_syntax && !highlighting_disabled,
            code_highlighting: !highlighting_disabled,
            emoji_completion,
        }
    }

    pub(crate) fn from_process() -> Self {
        Self::read(|key| std::env::var(key).ok(), false, true)
    }
}

pub(crate) fn install(options: TerminalOptions) {
    let _ = ACTIVE.set(options);
}

pub(crate) fn options() -> &'static TerminalOptions {
    ACTIVE.get_or_init(TerminalOptions::from_process)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pairs: &[(&str, &str)], disabled: bool) -> TerminalOptions {
        TerminalOptions::read(
            |key| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| (*value).to_owned())
            },
            disabled,
            true,
        )
    }

    #[test]
    fn defaults_keep_every_option_off_except_highlighting() {
        let options = read(&[], false);
        assert_eq!(options.prepark, Duration::ZERO);
        assert!(!options.accessibility);
        assert!(!options.ctrl_h_deletes_word);
        assert!(options.diff_highlighting && options.code_highlighting);
        assert!(!options.tmux_truecolor);
    }

    #[test]
    fn prepark_is_capped_and_switches_follow_their_documented_values() {
        let options = read(
            &[
                (PREPARK, "9000"),
                (ACCESSIBILITY, "1"),
                (TMUX_TRUECOLOR, "0"),
                (BS_AS_CTRL_BACKSPACE, "1"),
                (HIDE_CWD, "1"),
                (DISABLE_VIRTUAL_SCROLL, "1"),
                (FORCE_STRIKETHROUGH, "1"),
                (SYNTAX_HIGHLIGHT, "false"),
            ],
            false,
        );
        assert_eq!(options.prepark, PREPARK_CAP);
        assert!(options.accessibility && options.tmux_truecolor && options.ctrl_h_deletes_word);
        assert!(options.hide_cwd && options.virtual_scroll_disabled && options.force_strikethrough);
        assert!(!options.diff_highlighting);
        assert!(options.code_highlighting);
        assert_eq!(read(&[(PREPARK, "250")], false).prepark.as_millis(), 250);
        assert!(!read(&[(BS_AS_CTRL_BACKSPACE, "0")], false).ctrl_h_deletes_word);
        assert!(!read(&[(TMUX_TRUECOLOR, "")], false).tmux_truecolor);
        assert!(!read(&[("TERM", "dumb")], false).strikethrough);
        assert!(read(&[("TERM_PROGRAM", "WezTerm")], false).strikethrough);
        assert!(read(&[(FORCE_STRIKETHROUGH, "1")], false).strikethrough);
        let disabled = read(&[], true);
        assert!(!disabled.diff_highlighting && !disabled.code_highlighting);
    }
}
