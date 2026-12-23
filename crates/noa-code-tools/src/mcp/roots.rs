use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::watch;

use crate::{PermissionRules, permissions::Access};

#[derive(Clone)]
pub struct WorkspaceRoots {
    cwd: PathBuf,
    rules: Arc<PermissionRules>,
    file_uri: fn(&Path) -> Option<String>,
}

impl WorkspaceRoots {
    pub fn new(
        cwd: PathBuf,
        rules: Arc<PermissionRules>,
        file_uri: fn(&Path) -> Option<String>,
    ) -> Self {
        Self {
            cwd,
            rules,
            file_uri,
        }
    }

    pub(super) fn changes(&self) -> watch::Receiver<()> {
        self.rules.directory_changes()
    }

    pub(super) fn list(&self) -> Value {
        let mut seen = BTreeSet::new();
        let roots: Vec<_> = std::iter::once(self.cwd.clone())
            .chain(self.rules.additional_directories())
            .filter(|path| {
                path.is_absolute()
                    && path.is_dir()
                    && path.canonicalize().is_ok_and(|actual| actual == *path)
                    && self.rules.read_tool_access(&self.cwd, path, path, true) == Access::Allow
            })
            .filter_map(|path| {
                let uri = (self.file_uri)(&path)?;
                if !seen.insert(uri.clone()) {
                    return None;
                }
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                Some(json!({"uri":uri,"name":name}))
            })
            .collect();
        json!({"roots":roots})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{Connector, Discovered, IoFuture, StdioConfig, Transport};
    use std::time::Duration;

    struct LegacyStdio(PathBuf);

    impl Connector for LegacyStdio {
        fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
            Box::pin(async {
                StdioConfig {
                    command: "sh".into(),
                    args: vec!["fixture.sh".into()],
                    env: Default::default(),
                    allowlist_env: false,
                }
                .in_directory(self.0.clone())
                .open()
                .await
            })
        }
    }

    #[tokio::test]
    async fn roots_changes_notify_an_idle_legacy_server_and_it_can_read_the_new_list() {
        let area = crate::tempdir().unwrap();
        let cwd = area.path().canonicalize().unwrap();
        let added = cwd.join("additional");
        std::fs::create_dir(&added).unwrap();
        std::fs::write(
            cwd.join("fixture.sh"),
            r#"
while IFS= read -r request; do
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{}}' ;;
        *'"method":"notifications/initialized"'*) continue ;;
        *'"method":"notifications/roots/list_changed"'*)
            printf '%s\n' '{"jsonrpc":"2.0","id":"refresh","method":"roots/list"}'
            IFS= read -r reply || exit 1
            printf '%s\n' "$reply" >> roots.jsonl
            continue ;;
        *) exit 1 ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
        )
        .unwrap();
        let rules = Arc::new(PermissionRules::default());
        let roots = WorkspaceRoots::new(cwd.clone(), rules.clone(), |path| {
            Some(format!("file://{}", path.display()))
        });
        let server = Discovered::open_session_with_roots(
            "fixture",
            Box::new(LegacyStdio(cwd.clone())),
            None,
            None,
            false,
            Some(roots),
        )
        .await
        .unwrap();
        let log = cwd.join("roots.jsonl");
        for (index, kind, expected) in [(0, "addDirectories", 2), (1, "removeDirectories", 1)] {
            rules
                .apply_session_updates(
                    &cwd,
                    &json!([{"type":kind,"destination":"session","directories":[added]}]),
                    |_, _| Ok(true),
                )
                .unwrap();
            let reply = tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    if let Ok(lines) = std::fs::read_to_string(&log)
                        && let Some(line) = lines.lines().nth(index)
                        && let Ok(reply) = serde_json::from_str::<Value>(line)
                    {
                        return reply;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(reply["id"], "refresh", "{reply}");
            let roots = reply["result"]["roots"].as_array().unwrap();
            assert_eq!(roots.len(), expected, "{reply}");
            if expected == 2 {
                assert_eq!(roots[1]["name"], "additional");
            }
        }
        assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 2);
        server.connection_control().disconnect();
    }
}
