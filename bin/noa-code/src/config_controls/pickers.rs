use std::io;

use super::{
    Controls,
    choices::{
        CROSS_SESSION_INBOUND_LABEL, DIALOG_EXPIRY_LABEL, DIFF_TOOL_LABEL, EDITOR_MODE_CHOICES,
        EDITOR_MODE_LABEL, INBOUND_CHOICES, NOTIFICATION_CHOICES, QUESTION_TIMEOUT_LABEL,
        TIME_FORMAT_LABEL, choose_timeout,
    },
};
use crate::{
    peer_messaging::Inbound,
    settings::{DiffTool, TimeoutPreset},
    tui,
    wall_clock::TimeFormat,
};

impl Controls<'_> {
    pub(super) fn pick_time_format(
        &self,
        time_format: &TimeFormat,
        lock: Option<&'static str>,
    ) -> io::Result<()> {
        if let Some(reason) = lock {
            println!("{reason}");
        } else {
            let presets = TimeFormat::PRESETS;
            let choices = presets.each_ref().map(|preset| (preset.label(), false));
            let selected = presets
                .iter()
                .position(|preset| preset == time_format)
                .unwrap_or_default();
            if let Some((selection, _)) =
                tui::select_menu_item_at(TIME_FORMAT_LABEL, &choices, false, selected)?
            {
                println!("{}", self.save_time_format(presets[selection].clone()));
            }
        }
        Ok(())
    }

    pub(super) fn pick_diff_tool(
        &self,
        diff_tool: DiffTool,
        lock: Option<&'static str>,
    ) -> io::Result<()> {
        if let Some(reason) = lock {
            println!("{reason}");
        } else {
            let choices = DiffTool::CHOICES.map(|choice| (choice.value(), false));
            if let Some((selection, _)) = tui::select_menu_item_at(
                DIFF_TOOL_LABEL,
                &choices,
                false,
                usize::from(diff_tool == DiffTool::Terminal),
            )? {
                println!("{}", self.save_diff_tool(DiffTool::CHOICES[selection]));
            }
        }
        Ok(())
    }

    pub(super) fn pick_editor_mode(&self, vim: bool, lock: Option<&'static str>) -> io::Result<()> {
        if let Some(reason) = lock {
            println!("{reason}");
        } else {
            let choices = EDITOR_MODE_CHOICES.map(|(label, _)| (label, false));
            if let Some((index, _)) =
                tui::select_menu_item_at(EDITOR_MODE_LABEL, &choices, false, usize::from(vim))?
            {
                println!("{}", self.save_editor_mode(EDITOR_MODE_CHOICES[index].1));
            }
        }
        Ok(())
    }

    pub(super) async fn pick_notification(
        &self,
        selected: Option<usize>,
        overridden: bool,
    ) -> io::Result<()> {
        if let Some(reason) = self.notification_lock(overridden) {
            println!("{reason}");
        } else {
            let choices = NOTIFICATION_CHOICES.map(|(_, label)| (label, false));
            if let Some((index, _)) = tui::select_menu_item_at(
                "Local notifications",
                &choices,
                false,
                selected.unwrap_or_default(),
            )? {
                println!(
                    "{}",
                    self.save_notification(NOTIFICATION_CHOICES[index].0).await
                );
            }
        }
        Ok(())
    }

    pub(super) fn pick_question_timeout(&self, timeout: TimeoutPreset) -> io::Result<()> {
        if let Some(reason) = self.notification_lock(false) {
            println!("{reason}");
        } else if let Some(timeout) = choose_timeout(QUESTION_TIMEOUT_LABEL, timeout)? {
            println!("{}", self.save_question_timeout(timeout));
        }
        Ok(())
    }

    pub(super) fn pick_dialog_expiry(&self, expiry: TimeoutPreset) -> io::Result<()> {
        if let Some(reason) = self.notification_lock(false) {
            println!("{reason}");
        } else if let Some(expiry) = choose_timeout(DIALOG_EXPIRY_LABEL, expiry)? {
            println!("{}", self.save_dialog_expiry(expiry));
        }
        Ok(())
    }

    pub(super) fn pick_inbound(&self, inbound: Option<Inbound>) -> io::Result<()> {
        if let Some(reason) = self.notification_lock(false) {
            println!("{reason}");
        } else {
            let choices = INBOUND_CHOICES.map(|mode| (mode.label(), false));
            let selected = inbound
                .and_then(|mode| INBOUND_CHOICES.iter().position(|item| *item == mode))
                .unwrap_or_default();
            if let Some((index, _)) =
                tui::select_menu_item_at(CROSS_SESSION_INBOUND_LABEL, &choices, false, selected)?
            {
                println!(
                    "{}",
                    self.save_cross_session_inbound(INBOUND_CHOICES[index])
                );
            }
        }
        Ok(())
    }
}
