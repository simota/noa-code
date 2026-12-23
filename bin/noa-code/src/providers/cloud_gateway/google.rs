use noa_code_anthropic::valid_vertex_region;

use super::environment::{GOOGLE_ADC_COMMAND, GOOGLE_APPLICATION_CREDENTIALS, VERTEX_REGION};
use super::value;
use crate::settings::GatewaySettings;

pub(in crate::providers) fn google_adc_command(config: &GatewaySettings) -> String {
    match config
        .value(GOOGLE_APPLICATION_CREDENTIALS)
        .filter(|path| !path.trim().is_empty())
    {
        Some(path) => format!(
            "export {GOOGLE_APPLICATION_CREDENTIALS}='{}'; {GOOGLE_ADC_COMMAND}",
            path.replace('\'', "'\\''")
        ),
        None => GOOGLE_ADC_COMMAND.into(),
    }
}

pub(crate) fn vertex_region(config: &GatewaySettings) -> String {
    value(config, VERTEX_REGION)
        .filter(|region| valid_vertex_region(region))
        .unwrap_or_else(|| "us-east5".into())
}
