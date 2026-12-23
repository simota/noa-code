#[cfg(target_os = "linux")]
use super::super::supervisor::worker_command;
#[cfg(target_os = "linux")]
use super::*;
#[cfg(target_os = "linux")]
use tokio::io::AsyncWriteExt;

#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_worker_starts_from_the_running_image() {
    let command = worker_command(SandboxLimits::default()).unwrap();
    assert_eq!(command.as_std().get_program(), "/proc/self/exe");
}

#[cfg(target_os = "linux")]
#[test]
fn a_sandbox_worker_dies_with_the_thread_that_started_it() {
    let pid = std::thread::spawn(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut command = worker_command(SandboxLimits {
                timeout: None,
                ..SandboxLimits::default()
            })
            .unwrap();
            command.kill_on_drop(false);
            let mut child = command.spawn().unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let start = json!({"start": {
                "mode": "code",
                "source": "(async () => /(a+)+$/.test('a'.repeat(40) + 'b'))()"
            }});
            stdin
                .write_all(format!("{start}\n").as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let pid = child.id().unwrap();
            std::mem::forget(stdin);
            std::mem::forget(child);
            pid
        })
    })
    .join()
    .unwrap();
    let state = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(") ")
                    .and_then(|(_, rest)| rest.chars().next())
            })
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if state().is_none_or(|state| state == 'Z' || state == 'X') {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
    panic!("the sandbox worker outlived the thread that started it");
}
