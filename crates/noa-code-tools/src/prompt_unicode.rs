use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

static INVISIBLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Default_Ignorable_Code_Point}\p{Cc}\p{Zl}\p{Zp}--[\t\n\r]]")
        .expect("Unicode prompt character classes")
});
static WORD_RUN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{L}\p{N}][\p{L}\p{N}\p{M}]*").expect("Unicode prompt word characters")
});
static EMOJI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\p{Emoji}$").expect("Unicode emoji property"));
static PICTOGRAPH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\p{Extended_Pictographic}$").expect("Unicode pictographic property")
});
static JOINING_SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^[\p{Arabic}\p{Syriac}\p{Mandaic}\p{Nko}\p{Mongolian}",
        r"\p{Devanagari}\p{Bengali}\p{Gurmukhi}\p{Gujarati}\p{Oriya}",
        r"\p{Tamil}\p{Telugu}\p{Kannada}\p{Malayalam}\p{Sinhala}",
        r"\p{Myanmar}\p{Khmer}\p{Tibetan}]$",
    ))
    .expect("Unicode joining scripts")
});
static MONGOLIAN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\p{Mongolian}$").expect("Unicode Mongolian script"));
static FLAGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\x{1F3F4}\x{E0067}\x{E0062}",
        r"(?:\x{E0065}\x{E006E}\x{E0067}|\x{E0073}\x{E0063}\x{E0074}|\x{E0077}\x{E006C}\x{E0073})",
        r"\x{E007F}",
    ))
    .expect("emoji subdivision flags")
});

pub fn invisible_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut flags = FLAGS.find_iter(text).peekable();
    INVISIBLE.find_iter(text).filter_map(move |candidate| {
        while flags
            .peek()
            .is_some_and(|flag| flag.end() <= candidate.start())
        {
            flags.next();
        }
        if flags
            .peek()
            .is_some_and(|flag| flag.start() <= candidate.start())
        {
            return None;
        }
        let left = &text[..candidate.start()];
        let right = &text[candidate.end()..];
        let previous = left.chars().next_back();
        let next = right.chars().next();
        let character = candidate
            .as_str()
            .chars()
            .next()
            .expect("single Unicode character");
        let supported = match character {
            '\u{200c}' | '\u{200d}' => {
                previous.is_some_and(|ch| belongs(&JOINING_SCRIPT, ch))
                    && next.is_some_and(|ch| belongs(&JOINING_SCRIPT, ch))
                    || character == '\u{200d}'
                        && left
                            .chars()
                            .rev()
                            .find(|ch| {
                                !matches!(ch, '\u{fe0e}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}')
                            })
                            .is_some_and(|ch| belongs(&PICTOGRAPH, ch))
                        && next.is_some_and(|ch| belongs(&PICTOGRAPH, ch))
            }
            '\u{fe0e}' | '\u{fe0f}' => previous.is_some_and(|ch| belongs(&EMOJI, ch)),
            '\u{180b}'..='\u{180d}' | '\u{180f}' => {
                previous.is_some_and(|ch| ch.is_alphabetic() && belongs(&MONGOLIAN, ch))
            }
            _ => false,
        };
        (!supported).then(|| candidate.range())
    })
}

pub fn word_runs(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    WORD_RUN.find_iter(text).map(|word| word.range())
}

fn belongs(pattern: &Regex, ch: char) -> bool {
    pattern.is_match(ch.encode_utf8(&mut [0; 4]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_word_runs_keep_combining_marks_with_letters() {
        let text = "foo_bar/2.3 cafe\u{0301} 東京";
        let words: Vec<_> = word_runs(text).map(|range| &text[range]).collect();
        assert_eq!(words, ["foo", "bar", "2", "3", "cafe\u{0301}", "東京"]);
    }

    #[test]
    fn invisible_ranges_keep_joining_scripts_and_emoji_sequences() {
        let visible = "می\u{200c}خواهم क्\u{200d}ष ❤\u{fe0f} 👩🏽\u{200d}💻 ᠠ\u{180b} \u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}";
        assert_eq!(invisible_ranges(visible).count(), 0);
        let hidden = "\u{00ad}\u{200b}\u{202e}\u{2069}\u{feff}\u{e007f}\u{fe0f}\u{200d}\u{2028}";
        assert_eq!(invisible_ranges(hidden).count(), hidden.chars().count());
        assert_eq!(invisible_ranges("a\n\tb\r").count(), 0);
    }
}
