pub fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn escape_attribute(text: &str) -> String {
    escape_text(text).replace('"', "&quot;")
}

pub fn escape_path_attribute(path: &std::path::Path) -> String {
    escape_attribute(&path.to_string_lossy())
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
}

pub fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "a < b && c > \"d\" &lt; &amp;quot; &quot;";

    #[test]
    fn escaped_text_cannot_close_a_tag_or_attribute_and_reads_back_unchanged() {
        assert_eq!(escape_text("</x> & \""), "&lt;/x&gt; &amp; \"");
        assert_eq!(escape_attribute("</x> & \""), "&lt;/x&gt; &amp; &quot;");
        assert_eq!(unescape(&escape_text(SOURCE)), SOURCE);
        assert_eq!(unescape(&escape_attribute(SOURCE)), SOURCE);
    }

    #[test]
    fn a_path_attribute_stays_on_one_line() {
        assert_eq!(
            escape_path_attribute(std::path::Path::new("a\"\r\n<b>&")),
            "a&quot;&#13;&#10;&lt;b&gt;&amp;"
        );
    }
}
