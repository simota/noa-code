use crossterm::event::KeyCode;

#[derive(Default)]
pub(super) struct Picker {
    pub(super) turn: u64,
    pub(super) turns: Vec<u64>,
    pub(super) highlight: Option<usize>,
}

impl Picker {
    pub(super) fn replace(&mut self, turns: Vec<u64>) {
        self.highlight = self.highlight.filter(|_| !turns.is_empty()).map(|index| {
            let turn = self.number(index);
            turns
                .iter()
                .position(|&candidate| candidate == turn)
                .map_or(0, |index| index + 1)
        });
        self.turns = turns;
    }

    pub(super) fn open(&mut self) {
        self.highlight = Some(
            self.turns
                .iter()
                .position(|&turn| turn == self.turn)
                .map_or(0, |index| index + 1),
        );
    }

    pub(super) fn choose(&mut self, index: usize) {
        self.turn = self.number(index);
        self.highlight = None;
    }

    fn number(&self, index: usize) -> u64 {
        if index == 0 { 0 } else { self.turns[index - 1] }
    }

    pub(super) fn key(&mut self, key: KeyCode) -> bool {
        let index = self.highlight.expect("open source picker");
        match key {
            KeyCode::Up => self.highlight = Some(index.saturating_sub(1)),
            KeyCode::Down => self.highlight = Some((index + 1).min(self.turns.len())),
            KeyCode::Enter => {
                self.choose(index);
                return true;
            }
            KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab => self.highlight = None,
            _ => {}
        }
        false
    }

    pub(super) fn rows(&self, limit: usize) -> impl Iterator<Item = (usize, String)> + '_ {
        let selected = self.highlight.expect("open source picker");
        let first = (selected + 1).saturating_sub(limit);
        (first..=self.turns.len()).take(limit).map(move |index| {
            let number = self.number(index);
            let mark = if index == selected { "›" } else { " " };
            let name = if number == 0 {
                "Current".into()
            } else {
                format!("T{number}")
            };
            (index, format!("{mark} {name}"))
        })
    }
}
