use std::path::Path;
use std::sync::{Arc, Mutex};

use noa_code_tools::{PlanFile, ProtectedPaths};

use super::Controls;
use super::auto_mode::AutoModeSettings;
use crate::model_switch_hooks::ModelSwitchHooks;
use crate::settings::PermissionFiles;

impl Controls {
    pub(crate) fn with_sandbox_protection(mut self, protected: ProtectedPaths) -> Self {
        self.protected = protected;
        self
    }

    pub fn with_plan_file(mut self, plan: Arc<PlanFile>, show_context_clear: bool) -> Self {
        self.plan = Some(plan);
        self.editable_plan = true;
        self.show_context_clear = show_context_clear;
        self.update_prompt();
        self
    }

    pub(crate) fn with_read_only_plan(mut self, plan: Arc<PlanFile>) -> Self {
        self.plan = Some(plan);
        self
    }

    pub(crate) fn with_model_switch(
        mut self,
        hooks: ModelSwitchHooks,
        settings: &crate::settings::Settings,
    ) -> Self {
        self.model_switch = Some(Arc::new((hooks, settings.clone())));
        self
    }

    pub fn with_permission_files(
        mut self,
        files: PermissionFiles,
        tool_summary: Vec<String>,
    ) -> Self {
        self.files = files;
        self.tool_summary = tool_summary.into();
        self
    }

    pub(crate) fn with_auto_mode(
        mut self,
        settings: &crate::settings::Settings,
        user: Option<&Path>,
    ) -> Self {
        self.auto_mode = Some(Arc::new(AutoModeSettings {
            settings: settings.clone(),
            user: user.map(Path::to_owned),
            denials: Arc::default(),
            read_denials: Mutex::default(),
        }));
        self
    }
}
