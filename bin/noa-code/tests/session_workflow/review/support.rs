use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::noa_code_on_terminal;
use std::path::Path;
use std::process::Output;

pub(super) fn noa_code_with_approval(
    server: &FakeAnthropic,
    args: &[&str],
    stdin: &str,
    result: Option<&Path>,
) -> Output {
    noa_code_on_terminal(server, args, stdin, result, None)
}
