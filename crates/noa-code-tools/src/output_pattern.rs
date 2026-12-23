pub struct OutputPattern(regex::Regex);

impl OutputPattern {
    pub fn new(pattern: &str) -> Result<Self, regex::Error> {
        regex::Regex::new(pattern).map(Self)
    }

    pub fn has_group(&self, name: &str) -> bool {
        self.0.capture_names().flatten().any(|group| group == name)
    }

    pub fn matches<'a>(&'a self, text: &'a str) -> impl Iterator<Item = OutputMatch<'a>> {
        self.0.captures_iter(text).map(OutputMatch)
    }
}

pub struct OutputMatch<'a>(regex::Captures<'a>);

impl<'a> OutputMatch<'a> {
    pub fn entire(&self) -> (usize, &'a str) {
        let matched = self.0.get_match();
        (matched.start(), matched.as_str())
    }

    pub fn group(&self, name: &str) -> Option<&'a str> {
        self.0.name(name).map(|group| group.as_str())
    }
}
