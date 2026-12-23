use std::path::{Path, PathBuf};

use noa_code_tools::checkpoints::FileCheckpoints;

use crate::{
    output_styles::Styles, settings::Settings, tui,
    tui::permission_notifications::PermissionNotifications,
};

mod assignment;
mod choices;
mod menu;
mod pickers;
mod rows;
mod save;
mod setting;
mod state;
#[cfg(test)]
mod tests;

use setting::{MENU, SETTINGS, Setting};

pub(crate) fn command(prompt: &str) -> Option<&str> {
    let (command, argument) = tui::split_command(prompt);
    matches!(command, "/config" | "/settings").then_some(argument)
}

pub(crate) struct Controls<'a> {
    settings: &'a Settings,
    user: Option<&'a Path>,
    use_personal: bool,
    store: Option<FileCheckpoints>,
    checkpoints_enabled: bool,
    compaction_allowed: bool,
    output_styles: Option<&'a Styles<'a>>,
    themes: Option<&'a tui::theme::Themes<'a>>,
    global_agents_config: Option<PathBuf>,
    notifications: Option<&'a PermissionNotifications>,
    verbose_flag: bool,
    fullscreen: bool,
    ide: Option<&'a crate::ide::Session>,
}

impl<'a> Controls<'a> {
    pub(crate) fn settings(&self) -> &'a Settings {
        self.settings
    }

    pub(crate) fn new(
        settings: &'a Settings,
        user: Option<&'a Path>,
        use_personal: bool,
        store: Option<FileCheckpoints>,
        compaction_allowed: bool,
    ) -> Self {
        Self {
            settings,
            user,
            use_personal,
            checkpoints_enabled: settings.file_checkpointing().0
                && !settings.file_checkpointing_disabled()
                && store.is_some(),
            store,
            compaction_allowed,
            output_styles: None,
            themes: None,
            global_agents_config: None,
            notifications: None,
            verbose_flag: false,
            fullscreen: false,
            ide: None,
        }
    }

    pub(crate) fn with_verbose_flag(mut self, flag: bool) -> Self {
        self.verbose_flag = flag;
        self
    }

    pub(crate) fn set_fullscreen(&mut self, fullscreen: bool) {
        self.fullscreen = fullscreen;
    }

    pub(crate) fn with_global_agents_config(mut self, path: Option<PathBuf>) -> Self {
        self.global_agents_config = path;
        self
    }

    pub(crate) fn with_themes(mut self, themes: Option<&'a tui::theme::Themes<'a>>) -> Self {
        self.themes = themes;
        self
    }

    pub(crate) fn with_output_styles(mut self, styles: &'a Styles<'a>) -> Self {
        self.output_styles = Some(styles);
        self
    }

    pub(crate) fn with_notifications(
        mut self,
        notifications: Option<&'a PermissionNotifications>,
    ) -> Self {
        self.notifications = notifications;
        self
    }

    pub(crate) fn with_ide(mut self, ide: Option<&'a crate::ide::Session>) -> Self {
        self.ide = ide;
        self
    }

    pub(crate) fn store(&self) -> Option<FileCheckpoints> {
        self.store
            .as_ref()
            .filter(|_| self.checkpoints_enabled)
            .cloned()
    }

    pub(crate) fn auto_compaction_enabled(&self) -> bool {
        self.compaction_allowed && self.settings.auto_compaction_enabled()
    }

    pub(crate) fn idle_compaction_threshold(&self) -> Option<u64> {
        (self.auto_compaction_enabled()
            && self.settings.idle_compaction_preference().0
            && self.settings.prompt_cache_ttl() == noa_code_anthropic::CacheTtl::OneHour)
            .then(|| self.settings.idle_compaction_min_tokens())
    }
}
