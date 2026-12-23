use super::*;

pub struct Controls<'a> {
    pub(crate) settings: &'a Settings,
    pub(super) requested_effort: Option<&'a str>,
    pub(crate) launch_ultracode: bool,
    pub(super) fallback_flag: Option<&'a str>,
    pub(super) personal: Option<&'a Path>,
    pub session_effort: RefCell<Option<String>>,
    pub(super) sdk_effort: Cell<Option<&'static str>>,
    pub(super) session_ultracode: Cell<Option<bool>>,
    pub subagent_model: Option<SubagentModel>,
    pub compaction: CompactionControls,
    pub(super) launch_thinking: ThinkingConfig,
    pub(super) thinking: Cell<ThinkingConfig>,
    pub(super) session_thinking: Cell<Option<bool>>,
    pub(super) advisor_session_only: bool,
    pub(super) fast_options: Arc<RwLock<FastOptions>>,
    pub(super) fast_cooldown: FastModeCooldown,
    pub(super) gateway_models: Vec<GatewayModel>,
    pub(crate) model_diagnostics: Option<Arc<ModelDiagnostics>>,
    pub(super) model_availability: Option<Box<dyn Fn() -> Option<ModelAvailability> + Send + Sync>>,
    pub(super) confirmation_api: RefCell<Option<Api>>,
    pub(crate) switch_hooks: Option<ModelSwitchHooks>,
    pub(crate) model_access: Option<crate::model_access::Plan>,
}

impl<'a> Controls<'a> {
    pub fn new(
        settings: &'a Settings,
        requested_effort: Option<&'a str>,
        fallback_flag: Option<&'a str>,
        personal: Option<&'a Path>,
    ) -> Self {
        let thinking = settings.thinking_config();
        let launch_ultracode = requested_effort == Some("ultracode");
        Self {
            settings,
            requested_effort: if launch_ultracode {
                Some("xhigh")
            } else {
                requested_effort
            },
            launch_ultracode,
            fallback_flag,
            personal,
            session_effort: RefCell::default(),
            sdk_effort: Cell::new(None),
            session_ultracode: Cell::new(None),
            subagent_model: None,
            compaction: CompactionControls {
                launch: None,
                allowed: true,
                personal: Arc::default(),
            },
            launch_thinking: thinking,
            thinking: Cell::new(thinking),
            session_thinking: Cell::default(),
            advisor_session_only: false,
            fast_options: Arc::default(),
            fast_cooldown: FastModeCooldown::default(),
            gateway_models: Vec::new(),
            model_diagnostics: None,
            model_availability: None,
            confirmation_api: RefCell::new(None),
            switch_hooks: None,
            model_access: None,
        }
    }

    pub(crate) fn with_advisor_session_only(mut self, session_only: bool) -> Self {
        self.advisor_session_only = session_only;
        self
    }

    pub(crate) fn with_model_diagnostics(mut self, diagnostics: Option<ModelDiagnostics>) -> Self {
        self.model_diagnostics = diagnostics.map(Arc::new);
        self
    }

    pub(crate) fn set_gateway_models(&mut self, models: Vec<GatewayModel>) {
        self.gateway_models = models;
    }

    pub(crate) fn set_model_availability(&mut self, api: &Api) {
        self.model_availability = Some(Box::new(api.model_availability_source()));
    }
}
