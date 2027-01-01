use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

pub(crate) fn destination(home: &Path) -> PathBuf {
    let desktop = home.join("Desktop");
    if desktop.is_dir() {
        desktop
    } else {
        home.to_owned()
    }
}

pub(crate) fn write(home: &Path, millis: u64) -> io::Result<PathBuf> {
    let path = destination(home).join(format!("noa-code-{millis}-diagnostics.json"));
    let report = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "timestamp_ms": millis,
        "platform": std::env::consts::OS,
        "memory": memory(),
        "heap_snapshot": "not written: noa-code is a native binary without a JavaScript heap",
    });
    crate::sessions::write_private(
        &path,
        &serde_json::to_string_pretty(&report).expect("diagnostics JSON"),
    )?;
    Ok(path)
}

fn memory() -> Value {
    std::fs::read_to_string("/proc/self/status")
        .map(|status| Value::Object(proc_status(&status)))
        .unwrap_or_else(|_| ps_memory())
}

fn proc_status(status: &str) -> Map<String, Value> {
    const FIELDS: [(&str, &str); 8] = [
        ("VmRSS", "rss_bytes"),
        ("VmHWM", "peak_rss_bytes"),
        ("VmSize", "virtual_bytes"),
        ("VmData", "data_bytes"),
        ("RssAnon", "anonymous_rss_bytes"),
        ("RssFile", "file_rss_bytes"),
        ("RssShmem", "shared_rss_bytes"),
        ("Threads", "threads"),
    ];
    status
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            let (_, name) = FIELDS.iter().find(|(field, _)| *field == key)?;
            let mut parts = value.split_whitespace();
            let number: u64 = parts.next()?.parse().ok()?;
            let number = match parts.next() {
                Some("kB") => number * 1024,
                _ => number,
            };
            Some(((*name).to_owned(), Value::from(number)))
        })
        .collect()
}

fn ps_memory() -> Value {
    let output = noa_code_core::credential_free_command("ps")
        .args(["-o", "rss=,vsz=", "-p", &std::process::id().to_string()])
        .output();
    let text = output
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    let mut numbers = text
        .split_whitespace()
        .filter_map(|value| value.parse::<u64>().ok());
    match (numbers.next(), numbers.next()) {
        (Some(rss), Some(virtual_size)) => json!({
            "rss_bytes": rss * 1024,
            "virtual_bytes": virtual_size * 1024,
        }),
        _ => json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_status_fields_become_bytes() {
        let fields = proc_status("Name:\tnoa\nVmRSS:\t   2048 kB\nThreads:\t5\nVmPeak:\t1 kB\n");
        assert_eq!(fields["rss_bytes"], 2048 * 1024);
        assert_eq!(fields["threads"], 5);
        assert!(!fields.contains_key("VmPeak"));
    }

    #[test]
    fn diagnostics_go_to_the_desktop_when_it_exists_and_record_memory() {
        let home = noa_code_tools::tempdir().unwrap();
        let path = write(home.path(), 42).unwrap();
        assert_eq!(path, home.path().join("noa-code-42-diagnostics.json"));
        let report: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(report["memory"]["rss_bytes"].as_u64().unwrap() > 0);
        std::fs::create_dir(home.path().join("Desktop")).unwrap();
        assert_eq!(destination(home.path()), home.path().join("Desktop"));
    }
}
