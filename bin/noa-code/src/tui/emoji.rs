const SHORTCODES: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("-1", "👎"),
    ("100", "💯"),
    ("alarm_clock", "⏰"),
    ("angry", "😠"),
    ("apple", "🍎"),
    ("art", "🎨"),
    ("arrow_down", "⬇️"),
    ("arrow_left", "⬅️"),
    ("arrow_right", "➡️"),
    ("arrow_up", "⬆️"),
    ("baby", "👶"),
    ("balloon", "🎈"),
    ("bangbang", "‼️"),
    ("beer", "🍺"),
    ("bell", "🔔"),
    ("bike", "🚲"),
    ("bird", "🐦"),
    ("blush", "😊"),
    ("bomb", "💣"),
    ("book", "📖"),
    ("bookmark", "🔖"),
    ("boom", "💥"),
    ("brain", "🧠"),
    ("broken_heart", "💔"),
    ("bug", "🐛"),
    ("bulb", "💡"),
    ("cake", "🍰"),
    ("calendar", "📆"),
    ("camera", "📷"),
    ("cat", "🐱"),
    ("chart_with_upwards_trend", "📈"),
    ("check", "✔️"),
    ("clap", "👏"),
    ("clipboard", "📋"),
    ("closed_lock_with_key", "🔐"),
    ("cloud", "☁️"),
    ("coffee", "☕"),
    ("computer", "💻"),
    ("confused", "😕"),
    ("construction", "🚧"),
    ("cool", "🆒"),
    ("cry", "😢"),
    ("crystal_ball", "🔮"),
    ("dart", "🎯"),
    ("dog", "🐶"),
    ("dollar", "💵"),
    ("door", "🚪"),
    ("eyes", "👀"),
    ("fire", "🔥"),
    ("flushed", "😳"),
    ("gear", "⚙️"),
    ("gem", "💎"),
    ("ghost", "👻"),
    ("gift", "🎁"),
    ("globe_with_meridians", "🌐"),
    ("green_heart", "💚"),
    ("grin", "😁"),
    ("grinning", "😀"),
    ("hammer", "🔨"),
    ("hammer_and_wrench", "🛠️"),
    ("hand", "✋"),
    ("hankey", "💩"),
    ("heart", "❤️"),
    ("heart_eyes", "😍"),
    ("heavy_check_mark", "✔️"),
    ("heavy_minus_sign", "➖"),
    ("heavy_plus_sign", "➕"),
    ("hourglass", "⌛"),
    ("house", "🏠"),
    ("hugs", "🤗"),
    ("hushed", "😯"),
    ("information_source", "ℹ️"),
    ("innocent", "😇"),
    ("joy", "😂"),
    ("key", "🔑"),
    ("kiss", "💋"),
    ("label", "🏷️"),
    ("laughing", "😆"),
    ("leaves", "🍃"),
    ("link", "🔗"),
    ("lipstick", "💄"),
    ("lock", "🔒"),
    ("loudspeaker", "📢"),
    ("mag", "🔍"),
    ("mailbox", "📫"),
    ("memo", "📝"),
    ("microscope", "🔬"),
    ("money_with_wings", "💸"),
    ("moon", "🌙"),
    ("muscle", "💪"),
    ("mute", "🔇"),
    ("neutral_face", "😐"),
    ("no_entry", "⛔"),
    ("ok", "🆗"),
    ("ok_hand", "👌"),
    ("package", "📦"),
    ("partying_face", "🥳"),
    ("pencil2", "✏️"),
    ("pensive", "😔"),
    ("point_down", "👇"),
    ("point_left", "👈"),
    ("point_right", "👉"),
    ("point_up", "☝️"),
    ("pray", "🙏"),
    ("pushpin", "📌"),
    ("question", "❓"),
    ("rage", "😡"),
    ("raised_hands", "🙌"),
    ("recycle", "♻️"),
    ("red_circle", "🔴"),
    ("relaxed", "☺️"),
    ("relieved", "😌"),
    ("rewind", "⏪"),
    ("robot", "🤖"),
    ("rocket", "🚀"),
    ("rofl", "🤣"),
    ("rotating_light", "🚨"),
    ("scream", "😱"),
    ("see_no_evil", "🙈"),
    ("shield", "🛡️"),
    ("shrug", "🤷"),
    ("skull", "💀"),
    ("sleeping", "😴"),
    ("smile", "😄"),
    ("smiley", "😃"),
    ("smirk", "😏"),
    ("snail", "🐌"),
    ("snowflake", "❄️"),
    ("sob", "😭"),
    ("sparkles", "✨"),
    ("speech_balloon", "💬"),
    ("star", "⭐"),
    ("star2", "🌟"),
    ("stop_sign", "🛑"),
    ("sun", "☀️"),
    ("sunglasses", "😎"),
    ("sweat", "😓"),
    ("sweat_smile", "😅"),
    ("tada", "🎉"),
    ("thinking", "🤔"),
    ("thumbsdown", "👎"),
    ("thumbsup", "👍"),
    ("tired_face", "😫"),
    ("trophy", "🏆"),
    ("truck", "🚚"),
    ("umbrella", "☔"),
    ("unamused", "😒"),
    ("unlock", "🔓"),
    ("v", "✌️"),
    ("warning", "⚠️"),
    ("wave", "👋"),
    ("white_check_mark", "✅"),
    ("wink", "😉"),
    ("wrench", "🔧"),
    ("x", "❌"),
    ("yum", "😋"),
    ("zap", "⚡"),
    ("zzz", "💤"),
];
const LIMIT: usize = 8;

fn shortcode_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '+' | '-')
}

pub(super) fn query(draft: &str) -> Option<(&str, &str)> {
    let prefix = draft.trim_end_matches(|ch: char| !ch.is_whitespace());
    let token = draft[prefix.len()..].strip_prefix(':')?;
    (token.len() >= 2 && token.chars().all(shortcode_char)).then_some((prefix, token))
}

pub(super) fn suggestions(draft: &str) -> Vec<String> {
    let Some((prefix, query)) = query(draft) else {
        return Vec::new();
    };
    let starts = SHORTCODES
        .iter()
        .filter(|(name, _)| name.starts_with(query));
    let contains = SHORTCODES
        .iter()
        .filter(|(name, _)| !name.starts_with(query) && name.contains(query));
    let mut found: Vec<&str> = Vec::new();
    for (_, emoji) in starts.chain(contains) {
        if !found.contains(emoji) {
            found.push(emoji);
        }
    }
    found
        .into_iter()
        .take(LIMIT)
        .map(|emoji| format!("{prefix}{emoji}"))
        .collect()
}

pub(super) fn label(entry: &str, query: &str) -> Option<String> {
    SHORTCODES
        .iter()
        .filter(|(_, emoji)| *emoji == entry)
        .max_by_key(|(name, _)| {
            (
                name.starts_with(query),
                name.contains(query),
                std::cmp::Reverse(*name),
            )
        })
        .map(|(name, emoji)| format!("{emoji} :{name}:"))
}

pub(super) fn completed(before: &str) -> Option<(usize, &'static str)> {
    let body = before.strip_suffix(':')?;
    let start = body.rfind(':')?;
    let name = &body[start + 1..];
    let preceded = body[..start]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    if !preceded || name.is_empty() || !name.chars().all(shortcode_char) {
        return None;
    }
    let (_, emoji) = SHORTCODES.iter().find(|(code, _)| *code == name)?;
    Some((body[..start].chars().count(), emoji))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcode_queries_need_two_characters_after_a_colon_at_a_word_start() {
        assert_eq!(query("hi :he"), Some(("hi ", "he")));
        assert_eq!(query(":h"), None);
        assert_eq!(query("time 10:30"), None);
        assert_eq!(query("a :he art"), None);
    }

    #[test]
    fn suggestions_rank_prefix_matches_before_substring_matches() {
        let found = suggestions("ok :hea");
        assert_eq!(found.first().map(String::as_str), Some("ok ❤️"));
        assert!(found.len() <= LIMIT);
        assert_eq!(label("❤️", "hea").as_deref(), Some("❤️ :heart:"));
        assert_eq!(label("👍", "thumbs").as_deref(), Some("👍 :thumbsup:"));
        let checks = suggestions(":check");
        assert!(
            checks
                .iter()
                .enumerate()
                .all(|(index, entry)| !checks[..index].contains(entry)),
            "{checks:?}"
        );
        let contains = suggestions(":eart");
        assert!(contains.iter().any(|entry| entry == "❤️"));
        assert!(suggestions("plain").is_empty());
    }

    #[test]
    fn completed_shortcodes_report_their_start_and_emoji() {
        assert_eq!(completed("I :heart:"), Some((2, "❤️")));
        assert_eq!(completed(":tada:"), Some((0, "🎉")));
        assert_eq!(completed("10:30:"), None);
        assert_eq!(completed("x :unknown_code:"), None);
        assert_eq!(completed("x :heart"), None);
    }
}
