use noa_code_anthropic::{CloudGateway, CloudGatewayProtocol, vertex_model_id};

use super::aws::region_source_label;

pub(crate) struct CloudStatus {
    pub(crate) model: String,
    pub(crate) fields: Vec<(&'static str, String)>,
}

impl CloudStatus {
    pub(in crate::providers) fn from_gateway(
        gateway: &CloudGateway,
        model: &str,
        explicit: bool,
    ) -> Self {
        let model = noa_code_anthropic::strip_extended_context_suffix(model).unwrap_or(model);
        let (model, fields) = match gateway.protocol() {
            CloudGatewayProtocol::Bedrock | CloudGatewayProtocol::Mantle => {
                let provider = if gateway.mantle_alongside_invoke() {
                    "Amazon Bedrock + Amazon Bedrock (Mantle)"
                } else if gateway.protocol() == &CloudGatewayProtocol::Mantle {
                    "Amazon Bedrock (Mantle)"
                } else {
                    "Amazon Bedrock"
                };
                let mut fields = vec![("API provider", provider.to_owned())];
                if let Some(region) = gateway.bedrock_region() {
                    let source = region_source_label(region.source);
                    fields.push(("AWS region", format!("{}{source}", region.name)));
                    if let Some(location) = gateway
                        .bedrock_location(model)
                        .filter(|location| *location != region.name)
                    {
                        fields.push(("Effective region", location.to_owned()));
                    }
                }
                let model = gateway.mantle_model(model, explicit);
                return Self {
                    model: model.into_owned(),
                    fields,
                };
            }
            CloudGatewayProtocol::Vertex { project, region } => {
                let model = vertex_model_id(model, explicit);
                let mut fields = vec![
                    ("API provider", "Google Vertex AI".to_owned()),
                    ("GCP project", project.clone()),
                    ("Default region", region.clone()),
                ];
                if let Some(location) = gateway
                    .vertex_location(model)
                    .filter(|location| *location != region)
                {
                    fields.push(("Effective region", location.to_owned()));
                }
                (model, fields)
            }
            CloudGatewayProtocol::Foundry { resource } => {
                let destination = match resource {
                    Some(resource) => ("Foundry resource", resource.clone()),
                    None => ("Foundry base URL", base_without_query(gateway)),
                };
                (
                    model,
                    vec![("API provider", "Microsoft Foundry".into()), destination],
                )
            }
            CloudGatewayProtocol::ClaudeAws {
                workspace,
                region,
                custom_base,
                skip_auth,
            } => {
                let mut fields = vec![
                    ("API provider", "Claude Platform on AWS".into()),
                    ("Workspace ID", workspace.clone()),
                    ("AWS region", region.clone()),
                ];
                if *custom_base {
                    fields.push((
                        "Claude Platform on AWS base URL",
                        base_without_query(gateway),
                    ));
                }
                if *skip_auth {
                    fields.push(("AWS authentication", "Delegated to gateway".into()));
                }
                (model, fields)
            }
            CloudGatewayProtocol::ClaudeGoogleCloud {
                project,
                workspace,
                location,
                custom_base,
                skip_auth,
            } => {
                let mut fields = vec![
                    ("API provider", "Claude Platform on Google Cloud".into()),
                    ("GCP location", location.clone()),
                ];
                if let Some(project) = project {
                    fields.push(("GCP project", project.clone()));
                }
                if let Some(workspace) = workspace {
                    fields.push(("Workspace ID", workspace.clone()));
                }
                if *custom_base {
                    fields.push((
                        "Claude Platform on Google Cloud base URL",
                        base_without_query(gateway),
                    ));
                }
                if *skip_auth {
                    fields.push(("Google Cloud authentication", "Delegated to gateway".into()));
                }
                (model, fields)
            }
        };
        Self {
            model: model.to_owned(),
            fields,
        }
    }

    pub(crate) fn report(&self) -> String {
        self.fields
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .chain([("Model", self.model.as_str())])
            .map(|(name, value)| format!("{name}  {}", crate::tui::safe_text(value)))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn base_without_query(gateway: &CloudGateway) -> String {
    let mut base = gateway.base_url().clone();
    base.set_query(None);
    base.to_string()
}
