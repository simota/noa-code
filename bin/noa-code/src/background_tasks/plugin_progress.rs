use std::sync::atomic::Ordering;

use super::{Event, Tasks};

#[derive(Default, PartialEq, Eq)]
pub(super) enum PluginInstallStatus {
    #[default]
    Idle,
    Installing,
    Ready,
}

pub(crate) struct PluginInstallProgress {
    tasks: Tasks,
    changed: bool,
}

pub(crate) struct PluginUpdateProgress {
    tasks: Tasks,
}

impl Drop for PluginUpdateProgress {
    fn drop(&mut self) {
        self.tasks.0.plugin_update.store(false, Ordering::Release);
    }
}

impl PluginInstallProgress {
    pub(crate) fn complete(mut self, changed: bool) {
        self.changed = changed;
    }
}

impl Drop for PluginInstallProgress {
    fn drop(&mut self) {
        let mut status = self
            .tasks
            .0
            .plugin_install
            .lock()
            .expect("plugin installation");
        *status = if self.changed {
            PluginInstallStatus::Ready
        } else {
            PluginInstallStatus::Idle
        };
        if self.changed {
            self.tasks
                .0
                .data
                .lock()
                .expect("background tasks")
                .events
                .push(Event::PluginInstallReady);
            self.tasks.0.changed.notify_waiters();
        }
    }
}

impl Tasks {
    pub(crate) fn report_plugin_notice(&self, message: String) {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .events
            .push(Event::PluginNotice(message));
        self.0.changed.notify_waiters();
    }

    pub(crate) fn begin_plugin_install(&self) -> PluginInstallProgress {
        *self.0.plugin_install.lock().expect("plugin installation") =
            PluginInstallStatus::Installing;
        PluginInstallProgress {
            tasks: self.clone(),
            changed: false,
        }
    }

    pub(crate) fn installing_plugins(&self) -> bool {
        *self.0.plugin_install.lock().expect("plugin installation")
            == PluginInstallStatus::Installing
    }

    pub(crate) fn begin_plugin_update(&self) -> PluginUpdateProgress {
        self.0.plugin_update.store(true, Ordering::Release);
        PluginUpdateProgress {
            tasks: self.clone(),
        }
    }

    pub(crate) fn observing_plugin_changes(&self) -> bool {
        self.installing_plugins() || self.0.plugin_update.load(Ordering::Acquire)
    }

    pub(crate) fn take_plugin_install_ready(&self) -> bool {
        let mut status = self.0.plugin_install.lock().expect("plugin installation");
        if *status == PluginInstallStatus::Ready {
            *status = PluginInstallStatus::Idle;
            true
        } else {
            false
        }
    }

    pub(crate) fn discard_plugin_notices(&self) {
        self.take_plugin_install_ready();
        self.0
            .data
            .lock()
            .expect("background tasks")
            .events
            .retain(|event| !matches!(event, Event::PluginNotice(_) | Event::PluginInstallReady));
    }
}
