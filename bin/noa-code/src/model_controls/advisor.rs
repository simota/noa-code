use super::*;

impl<'a> Controls<'a> {
    pub(super) fn advisor_command(
        &self,
        argument: &str,
        environment: Environment,
        current: &SelectedModel,
    ) -> io::Result<Action> {
        let settings = self.settings;
        if settings.advisor_disabled()
            || current.backend != Backend::Anthropic
            || crate::providers::cloud_advisor_unavailable(&settings.active_gateway_settings())
        {
            return Ok(Action::Notice(
                "The advisor is unavailable in this session.".into(),
            ));
        }
        let selected = match settings.advisor_model() {
            Ok(model) => model,
            Err(error) => return Ok(Action::Notice(tui::safe_text(&error))),
        };
        let executor = settings.request_model(
            current.backend,
            &current.model,
            settings.permissions.planning(),
        );
        let pairing = |model: &str| self.advisor_order(model, &executor);
        let active =
            |model: &str| matches!(pairing(model), Some(Ordering::Equal | Ordering::Greater));
        let inactive_note = |report: &mut String, model: &str| match pairing(model) {
            Some(Ordering::Less) => report.push_str(&format!(
                "\n{} ranks below the main model ({}). Eligible subagents can still use it.",
                tui::safe_text(model),
                tui::safe_text(&executor)
            )),
            None => report.push_str(&format!(
                "\nThe advisor is inactive with {}.",
                tui::safe_text(&executor)
            )),
            Some(Ordering::Equal | Ordering::Greater) => (),
        };
        if argument.is_empty() && matches!(environment, Environment::Print) {
            let mut report = selected.as_deref().map_or_else(
                || "Advisor off".to_owned(),
                |model| format!("Advisor {}", tui::safe_text(model)),
            );
            if let Some(model) = selected.as_deref() {
                inactive_note(&mut report, model);
            }
            report.push_str("\nUse /advisor fable, /advisor opus, /advisor sonnet, a full model ID, or /advisor off.");
            return Ok(Action::Notice(report));
        }
        let choice = if argument.is_empty() {
            let picker = advisor_picker(settings, selected.as_deref(), &active);
            tui::select_model_setting(
                "Advisor model",
                &picker,
                matches!(environment, Environment::Rich),
            )?
        } else {
            Some(tui::SettingChoice {
                value: argument.to_owned(),
                save: true,
                effort: None,
            })
        };
        let Some(choice) = choice else {
            return Ok(Action::Notice("Advisor unchanged.".into()));
        };
        let model = if choice.value == "off" {
            None
        } else {
            match settings.resolve_advisor_model(&choice.value) {
                Ok(model) => Some(model),
                Err(error) => return Ok(Action::Notice(tui::safe_text(&error))),
            }
        };
        let mut report = model.as_deref().map_or_else(
            || "Advisor off".to_owned(),
            |model| format!("Advisor set to {}", tui::safe_text(model)),
        );
        if let Some(model) = model.as_deref() {
            inactive_note(&mut report, model);
        }
        if choice.save
            && !self.advisor_session_only
            && !settings.bare()
            && let Some(user) = self.personal
            && let Err(error) =
                settings.save_advisor_model(user, model.as_ref().map(|_| choice.value.as_str()))
        {
            report.push_str(&format!(
                "\nCannot save the advisor for new sessions ({error})."
            ));
        }
        settings.set_session_advisor(model);
        Ok(Action::Notice(report))
    }

    fn advisor_order(&self, advisor: &str, executor: &str) -> Option<Ordering> {
        let advisor = noa_code_anthropic::advisor_rank(advisor).filter(|rank| *rank > 0)?;
        let executor =
            noa_code_anthropic::advisor_rank(self.settings.model_behavior_reference(executor))?;
        Some(advisor.cmp(&executor))
    }

    pub(crate) fn advisor_startup_notice(
        &self,
        (provider, api): (Backend, &Api),
        model: &str,
        interactive: bool,
        slash_commands: bool,
    ) -> Option<String> {
        if provider != Backend::Anthropic || !api.supports_advisor() {
            return None;
        }
        let advisor = self.settings.advisor_model().ok().flatten()?;
        let executor =
            self.settings
                .request_model(provider, model, self.settings.permissions.planning());
        let order = self.advisor_order(&advisor, &executor)?;
        if !interactive {
            return (order == Ordering::Less && self.settings.flag_advisor_model.is_some()).then(|| {
                format!(
                    "{:?} cannot advise {:?}. The advisor must rank at least as high as the main model.",
                    tui::safe_text(&advisor),
                    tui::safe_text(&executor),
                )
            });
        }
        let mut notice = if order == Ordering::Less {
            "Advisor is inactive on the main model. Subagents may use more tokens".to_owned()
        } else {
            "Experimental Advisor is on and may use more tokens".to_owned()
        };
        if slash_commands {
            notice.push_str(" · /advisor");
        }
        Some(notice)
    }
}

fn advisor_picker(
    settings: &Settings,
    selected: Option<&str>,
    active: &dyn Fn(&str) -> bool,
) -> ModelPicker {
    let mut picker = ModelPicker::default();
    let mut seen = BTreeSet::new();
    let models = ["opus", "sonnet", "fable"]
        .into_iter()
        .filter_map(|alias| settings.resolve_advisor_model(alias).ok())
        .chain(settings.advisor_models().map(str::to_owned))
        .chain(selected.map(str::to_owned));
    picker.options.push(("off".into(), None));
    picker.current = selected.is_none().then_some(0);
    picker
        .details
        .insert("off".into(), ("No advisor".into(), None));
    for model in models.filter(|model| seen.insert(model.clone())) {
        picker.details.insert(
            model.clone(),
            (
                picker_model_name(&model),
                (!active(&model)).then(|| "Requires a compatible main model".into()),
            ),
        );
        if selected == Some(model.as_str()) {
            picker.selected = picker.options.len();
            picker.current = Some(picker.selected);
        }
        picker.options.push((model, None));
    }
    picker
}
