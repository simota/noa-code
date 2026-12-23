use std::path::Path;

use crate::hooks;

pub(crate) fn check_pkill_self(command: &str, pid: u32) -> Option<String> {
    check_pkill_script(command, pid, 0)
}

fn check_pkill_script(command: &str, pid: u32, depth: u8) -> Option<String> {
    if depth >= 8 {
        return None;
    }
    let (calls, _) = hooks::shell_calls(command);
    for call in calls {
        let Some((program, args)) = call.split_first() else {
            continue;
        };
        let name = Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(program);
        if name == "pkill" {
            if let Some(pgrep_args) = pkill_to_pgrep_args(args)
                && pgrep_matches_pid(&pgrep_args, pid)
            {
                return Some(format!(
                    "pkill: refusing to run — this pattern matches the Claude CLI process (PID {pid}). Narrow the pattern, or target your own children with `pkill -P $$ ...`."
                ));
            }
        } else if matches!(name, "bash" | "sh" | "dash" | "zsh" | "ksh")
            && let Some(nested) = shell_c_script(args)
            && let Some(refusal) = check_pkill_script(nested, pid, depth + 1)
        {
            return Some(refusal);
        }
    }
    None
}

fn shell_c_script(args: &[String]) -> Option<&str> {
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            return None;
        }
        if arg == "-c" || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c')) {
            return args.get(index + 1).map(String::as_str);
        }
        index += 1;
    }
    None
}

fn is_pkill_signal_flag(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('-') {
        return false;
    }
    if rest.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    let upper = rest.strip_prefix("SIG").unwrap_or(rest);
    matches!(
        upper,
        "HUP"
            | "INT"
            | "QUIT"
            | "ILL"
            | "TRAP"
            | "ABRT"
            | "BUS"
            | "FPE"
            | "KILL"
            | "USR1"
            | "SEGV"
            | "USR2"
            | "PIPE"
            | "ALRM"
            | "TERM"
            | "CHLD"
            | "CONT"
            | "STOP"
            | "TSTP"
            | "TTIN"
            | "TTOU"
            | "URG"
            | "XCPU"
            | "XFSZ"
            | "VTALRM"
            | "PROF"
            | "WINCH"
            | "IO"
            | "PWR"
            | "SYS"
    )
}

fn pkill_to_pgrep_args(args: &[String]) -> Option<Vec<String>> {
    let mut pgrep = Vec::new();
    let mut options = true;
    let mut index = 0;
    let mut has_criteria = false;
    while index < args.len() {
        let arg = &args[index];
        if options && arg == "--" {
            options = false;
            pgrep.push(arg.clone());
            index += 1;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            if arg == "--signal"
                || arg == "-q"
                || arg == "--queue"
                || arg == "-T"
                || arg == "--timeout"
            {
                index += 2;
                continue;
            }
            if arg.starts_with("--signal=")
                || arg.starts_with("--queue=")
                || arg.starts_with("--timeout=")
                || arg == "-e"
                || arg == "--echo"
                || arg == "-c"
                || arg == "--count"
                || arg == "-L"
                || arg == "--logpidfile"
                || is_pkill_signal_flag(arg)
            {
                index += 1;
                continue;
            }
            if arg == "-P" || arg == "--parent" {
                let value = args.get(index + 1)?;
                if value == "$$" {
                    return None;
                }
                pgrep.push(arg.clone());
                pgrep.push(value.clone());
                has_criteria = true;
                index += 2;
                continue;
            }
            if let Some(value) = arg.strip_prefix("--parent=") {
                if value == "$$" {
                    return None;
                }
                pgrep.push(arg.clone());
                has_criteria = true;
                index += 1;
                continue;
            }
            if matches!(
                arg.as_str(),
                "-u" | "-U"
                    | "-G"
                    | "-s"
                    | "-g"
                    | "-t"
                    | "-F"
                    | "-r"
                    | "-O"
                    | "--euid"
                    | "--uid"
                    | "--group"
                    | "--session"
                    | "--pgroup"
                    | "--terminal"
                    | "--pidfile"
                    | "--runstates"
                    | "--older"
                    | "--ns"
                    | "--nslist"
            ) {
                pgrep.push(arg.clone());
                if let Some(value) = args.get(index + 1) {
                    pgrep.push(value.clone());
                }
                has_criteria = true;
                index += 2;
                continue;
            }
            pgrep.push(arg.clone());
            index += 1;
            continue;
        }
        pgrep.push(arg.clone());
        has_criteria = true;
        index += 1;
    }
    has_criteria.then_some(pgrep)
}

fn pgrep_matches_pid(pgrep_args: &[String], pid: u32) -> bool {
    let Ok(output) = std::process::Command::new("pgrep")
        .args(pgrep_args)
        .output()
    else {
        return false;
    };
    let target = pid.to_string();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.trim() == target)
}
