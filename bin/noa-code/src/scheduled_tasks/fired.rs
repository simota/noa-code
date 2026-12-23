use super::Cron;
use super::state::Dynamic;

pub struct Fired {
    pub prompt: String,
    pub(super) dynamic: Option<Dynamic>,
    pub(super) cadence: String,
}

impl Fired {
    pub(super) fn cron(prompt: String, cron: &Cron, recurring: bool) -> Self {
        Self {
            prompt,
            dynamic: None,
            cadence: if recurring {
                format!("Cron {}", cron.expression)
            } else {
                "Once".into()
            },
        }
    }
}
