use std::io::{self, IsTerminal};

use super::{Controls, Setting, rows::MenuRows};
use crate::tui;

impl Controls<'_> {
    pub(crate) async fn show(
        &mut self,
        argument: &str,
        rich: bool,
        (model, thinking_lock): (&str, Option<&'static str>),
        plugin_labels: &[&str],
        mut configure_model: impl AsyncFnMut(Option<&str>) -> String,
    ) -> io::Result<Option<usize>> {
        if !argument.is_empty() {
            println!("{}", self.apply_settings(argument, configure_model).await);
            return Ok(None);
        }
        let rows = self.menu_rows(rich, model, thinking_lock);
        if rich || tui::screen_reader::enabled() {
            let options: Vec<_> = rows
                .labels
                .iter()
                .map(String::as_str)
                .chain(plugin_labels.iter().copied())
                .map(|label| (label, false))
                .collect();
            if let Some((index, _)) = tui::select_settings_item("Settings", &options)? {
                if index >= rows.labels.len() {
                    return Ok(Some(index - rows.labels.len()));
                }
                self.select_row(index, &rows, rich, thinking_lock, &mut configure_model)
                    .await?;
            }
        } else {
            println!("{}\n{}", rows.labels.join("\n"), self.usage());
            if !plugin_labels.is_empty() {
                if io::stdin().is_terminal() {
                    return crate::plugin_menu("Plugin settings", plugin_labels, 0, false);
                }
                println!("{}", plugin_labels.join("\n"));
            }
        }
        Ok(None)
    }

    async fn select_row(
        &mut self,
        index: usize,
        rows: &MenuRows,
        rich: bool,
        thinking_lock: Option<&'static str>,
        configure_model: &mut impl AsyncFnMut(Option<&str>) -> String,
    ) -> io::Result<()> {
        if Some(index) == rows.theme_index
            && let Some(themes) = self.themes
        {
            if let Some(message) = themes.choose(rich)? {
                println!("{message}");
            }
            return Ok(());
        }
        if index == rows.time_format_index {
            return self.pick_time_format(&rows.time_format, rows.time_format_lock);
        }
        if Some(index) == rows.diff_index {
            return self.pick_diff_tool(rows.diff_tool, rows.diff_lock);
        }
        if index == rows.editor_context_index {
            let setting = Setting::ExternalEditorContext;
            println!("{}", self.save(setting, !self.enabled(setting)));
            return Ok(());
        }
        if index == rows.editor_mode_index {
            return self.pick_editor_mode(rows.vim, rows.editor_mode_lock);
        }
        if index == rows.notifications_index {
            return self
                .pick_notification(rows.notification_selected, rows.notification_overridden)
                .await;
        }
        if let Some((row, timeout)) = rows.question_timeout
            && index == row
        {
            return self.pick_question_timeout(timeout);
        }
        if let Some((row, inbound)) = rows.inbound
            && index == row
        {
            return self.pick_inbound(inbound);
        }
        if let Some((row, expiry)) = rows.dialog_expiry
            && index == row
        {
            return self.pick_dialog_expiry(expiry);
        }
        if index == rows.menu.len() {
            if let Some(message) = self.output_styles.expect("output style menu").choose()? {
                println!("{message}");
            }
            return Ok(());
        }
        let message = if let Some(setting) = rows.menu[index] {
            match self.fixed(setting, thinking_lock) {
                Some(reason) => reason.into(),
                None => self.save(setting, !self.enabled(setting)),
            }
        } else {
            configure_model(None).await
        };
        println!("{message}");
        Ok(())
    }
}
