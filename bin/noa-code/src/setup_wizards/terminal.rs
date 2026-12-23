use std::io::{self, Write};

use super::Prompts;
use crate::tui;

pub(super) struct Terminal {
    pub(super) rich: bool,
}

impl Prompts for Terminal {
    fn choose(
        &mut self,
        title: &str,
        options: &[String],
        selected: usize,
    ) -> io::Result<Option<usize>> {
        if self.rich || tui::screen_reader::enabled() {
            let options: Vec<_> = options
                .iter()
                .map(|option| (option.as_str(), false))
                .collect();
            return tui::select_menu_item_at(title, &options, false, selected)
                .map(|choice| choice.map(|(index, _)| index));
        }
        println!("{title}");
        for (index, option) in options.iter().enumerate() {
            println!("  {}. {option}", index + 1);
        }
        loop {
            let Some(reply) = self.ask("Choose a number", Some(&(selected + 1).to_string()))?
            else {
                return Ok(None);
            };
            if let Some(index) = reply
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|index| index.checked_sub(1))
                .filter(|index| *index < options.len())
            {
                return Ok(Some(index));
            }
            println!("Choose a number from 1 to {}.", options.len());
        }
    }

    fn ask(&mut self, question: &str, default: Option<&str>) -> io::Result<Option<String>> {
        match default {
            Some(default) => print!("{question} [{}]: ", tui::safe_text(default)),
            None => print!("{question}: "),
        }
        io::stdout().flush()?;
        let Some(reply) = crate::terminal_reply(&io::stdin(), self.rich)? else {
            return Ok(None);
        };
        let reply = reply.trim();
        Ok(Some(match default {
            Some(default) if reply.is_empty() => default.to_owned(),
            _ => reply.to_owned(),
        }))
    }

    fn ask_secret(&mut self, question: &str) -> io::Result<Option<String>> {
        let answer = crate::mcp::read_hidden(question);
        eprintln!();
        match answer {
            Ok(answer) => Ok(Some(answer)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn say(&mut self, text: &str) {
        println!("{text}");
    }
}
