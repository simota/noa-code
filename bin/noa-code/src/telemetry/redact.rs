use std::collections::BTreeMap;

use serde_json::{Map, Value};

const MANAGED_SETTINGS_MAX_BYTES: usize = 8 * 1024;
const REDACTED: &str = "[REDACTED]";

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub(crate) struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    total_bytes: u64,
}

impl Sha256 {
    pub(crate) fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0; 64],
            buffered: 0,
            total_bytes: 0,
        }
    }

    pub(crate) fn update(&mut self, mut input: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(input.len() as u64);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(input.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&input[..take]);
            self.buffered += take;
            input = &input[take..];
            if self.buffered == 64 {
                let block = self.buffer;
                Self::compress(&mut self.state, &block);
                self.buffered = 0;
            }
        }
        let (chunks, remainder) = input.as_chunks::<64>();
        for chunk in chunks {
            Self::compress(&mut self.state, chunk);
        }
        if !remainder.is_empty() {
            self.buffer[..remainder.len()].copy_from_slice(remainder);
            self.buffered = remainder.len();
        }
    }

    pub(crate) fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.buffer[self.buffered] = 0x80;
        self.buffered += 1;
        if self.buffered > 56 {
            self.buffer[self.buffered..].fill(0);
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffered = 0;
        }
        self.buffer[self.buffered..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        Self::compress(&mut self.state, &block);
        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }

    fn compress(state: &mut [u32; 8], chunk: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

pub(crate) fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hasher.finalize_hex()
}

pub(crate) fn canonical_json(value: &Value) -> String {
    let sorted = sort_keys(value);
    serde_json::to_string(&sorted).unwrap_or_default()
}

fn sort_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let ordered: BTreeMap<&str, Value> = map
                .iter()
                .map(|(k, v)| (k.as_str(), sort_keys(v)))
                .collect();
            let mut out = Map::new();
            for (k, v) in ordered {
                out.insert(k.to_owned(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

pub(crate) fn redact_managed_settings(resolved: &Map<String, Value>) -> (String, bool, String) {
    let raw_canonical = canonical_json(&Value::Object(resolved.clone()));
    let digest = sha256_hex(raw_canonical.as_bytes());
    let redacted = redact_object(resolved, &[]);
    let json = serde_json::to_string(&Value::Object(redacted)).unwrap_or_default();
    if json.len() <= MANAGED_SETTINGS_MAX_BYTES {
        (json, false, digest)
    } else {
        let cut = json.floor_char_boundary(MANAGED_SETTINGS_MAX_BYTES);
        (json[..cut].to_owned(), true, digest)
    }
}

fn redact_object(map: &Map<String, Value>, path: &[&str]) -> Map<String, Value> {
    let ordered: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
    let mut out = Map::new();
    for (key, value) in ordered {
        let mut next_path = path.to_vec();
        next_path.push(key);
        if path.is_empty() && !is_known_setting_key(key) {
            continue;
        }
        out.insert(key.to_owned(), redact_value(value, &next_path));
    }
    out
}

fn redact_value(value: &Value, path: &[&str]) -> Value {
    if matches!(path, ["vimInsertModeRemaps"]) {
        return Value::String(REDACTED.into());
    }
    if matches!(path, ["sandbox", "ignoreViolations"])
        && let Some(map) = value.as_object()
    {
        let paths: Vec<Value> = map
            .values()
            .map(|entry| redact_value(entry, &["sandbox", "ignoreViolations", "entry"]))
            .collect();
        return Value::Array(paths);
    }
    if matches!(
        path,
        ["sandbox", "network", "httpProxyPort" | "socksProxyPort"]
    ) {
        return Value::String(REDACTED.into());
    }
    if matches!(path, ["permissions", "allow" | "deny" | "ask"])
        && let Some(items) = value.as_array()
    {
        return Value::Array(
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(redact_permission_rule)
                        .map_or_else(|| Value::String(REDACTED.into()), Value::String)
                })
                .collect(),
        );
    }
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(text) => {
            if is_fixed_enum_field(path, text) {
                Value::String(text.clone())
            } else {
                Value::String(REDACTED.into())
            }
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| redact_value(item, path)).collect())
        }
        Value::Object(map) => {
            if matches!(path, ["env"]) {
                let mut out = Map::new();
                let ordered: BTreeMap<&str, &Value> =
                    map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                for (k, _) in ordered {
                    out.insert(k.to_owned(), Value::String(REDACTED.into()));
                }
                Value::Object(out)
            } else {
                Value::Object(redact_object(map, path))
            }
        }
    }
}

fn redact_permission_rule(rule: &str) -> String {
    let trimmed = rule.trim();
    if let Some((tool, _)) = trimmed.split_once('(') {
        let tool = tool.trim();
        if is_builtin_or_mcp_tool(tool) {
            return format!("{tool}({REDACTED})");
        }
        return REDACTED.into();
    }
    if is_builtin_or_mcp_tool(trimmed) {
        trimmed.to_owned()
    } else {
        REDACTED.into()
    }
}

fn is_builtin_or_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp__")
        || matches!(
            name,
            "Read"
                | "Edit"
                | "Write"
                | "Bash"
                | "Glob"
                | "Grep"
                | "WebFetch"
                | "WebSearch"
                | "NotebookEdit"
                | "Agent"
                | "Task"
                | "Skill"
                | "AskUserQuestion"
                | "TodoWrite"
                | "Monitor"
                | "CronCreate"
                | "CronList"
                | "CronDelete"
                | "ScheduleWakeup"
                | "EnterPlanMode"
                | "ExitPlanMode"
                | "read"
                | "edit"
                | "write"
                | "bash"
                | "glob"
                | "grep"
        )
}

fn is_fixed_enum_field(path: &[&str], value: &str) -> bool {
    match path {
        ["permissions", "defaultMode"] => matches!(
            value,
            "default" | "plan" | "acceptEdits" | "bypassPermissions" | "dontAsk" | "auto"
        ),
        [
            "permissions",
            "disableAutoMode" | "disableBypassPermissionsMode",
        ]
        | ["disableAutoMode"] => value == "disable",
        ["managedSourcesBehavior"] | ["parentSettingsBehavior"] => {
            matches!(value, "first-wins" | "merge")
        }
        ["effortLevel" | "maxEffortLevel"] => {
            matches!(
                value,
                "low" | "medium" | "high" | "xhigh" | "max" | "ultracode"
            )
        }
        ["promptCacheTtl" | "subagentPromptCacheTtl"] => matches!(value, "5m" | "1h"),
        ["autoUpdatesChannel"] => matches!(value, "latest" | "stable"),
        ["tui"] => matches!(value, "default" | "fullscreen"),
        ["teammateMode"] => matches!(value, "auto" | "in-process" | "tmux"),
        _ if path.last() == Some(&"type") && path.first() == Some(&"hooks") => {
            matches!(value, "command" | "http" | "prompt" | "agent")
        }
        _ => false,
    }
}

fn is_known_setting_key(key: &str) -> bool {
    matches!(
        key,
        "env"
            | "model"
            | "advisorModel"
            | "agent"
            | "outputStyle"
            | "theme"
            | "alwaysThinkingEnabled"
            | "showThinkingSummaries"
            | "useAutoModeDuringPlan"
            | "autoCompactEnabled"
            | "autoMemoryEnabled"
            | "autoMemoryDirectory"
            | "idleCompaction"
            | "promptCacheTtl"
            | "subagentPromptCacheTtl"
            | "autoCompactWindow"
            | "effortLevel"
            | "maxEffortLevel"
            | "ultracode"
            | "disableWorkflows"
            | "disableBundledSkills"
            | "modelSettings"
            | "modelOverrides"
            | "modelPricing"
            | "fallbackModel"
            | "availableModels"
            | "availableModelsMatch"
            | "deniedModels"
            | "enforceAvailableModels"
            | "modelPicker"
            | "apiKeyHelper"
            | "otelHeadersHelper"
            | "gcpAuthRefresh"
            | "awsAuthRefresh"
            | "awsCredentialExport"
            | "showClearContextOnPlanAccept"
            | "cleanupPeriodDays"
            | "fileCheckpointingEnabled"
            | "respondToBashCommands"
            | "language"
            | "companyAnnouncements"
            | "plansDirectory"
            | "includeGitInstructions"
            | "prUrlTemplate"
            | "respectGitignore"
            | "showTurnDuration"
            | "preferredNotifChannel"
            | "terminalTitleFromRename"
            | "terminalProgressBarEnabled"
            | "prefersReducedMotion"
            | "spinnerTipsEnabled"
            | "spinnerVerbs"
            | "maxProseWidth"
            | "verbose"
            | "viewMode"
            | "tui"
            | "vimInsertModeRemaps"
            | "autoScrollEnabled"
            | "wheelScrollAccelerationEnabled"
            | "awaySummaryEnabled"
            | "promptSuggestionEnabled"
            | "askUserQuestionTimeout"
            | "dialogExpiry"
            | "teammateMode"
            | "disableAgentView"
            | "defaultToAgentsView"
            | "claudeMdExcludes"
            | "worktree"
            | "autoMode"
            | "disableAutoMode"
            | "skillOverrides"
            | "permissions"
            | "sandbox"
            | "hooks"
            | "disableAllHooks"
            | "allowManagedHooksOnly"
            | "allowManagedPermissionRulesOnly"
            | "disableSkillShellExecution"
            | "allowedHttpHookUrls"
            | "httpHookAllowedEnvVars"
            | "enabledPlugins"
            | "pluginConfigs"
            | "extraKnownMarketplaces"
            | "strictKnownMarketplaces"
            | "disableSideloadFlags"
            | "disableCommandPluginSources"
            | "allowedMcpServers"
            | "deniedMcpServers"
            | "allowManagedMcpServersOnly"
            | "disableDirectMcpSkills"
            | "managedSourcesBehavior"
            | "parentSettingsBehavior"
            | "autoUpdatesChannel"
            | "forceRemoteSettingsRefresh"
            | "requiredMinimumVersion"
            | "requiredMaximumVersion"
            | "allowedProviders"
            | "fastMode"
    )
}

pub(crate) fn redact_thinking_in_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("thinking") {
                let mut out = Map::new();
                for (key, entry) in map {
                    if key == "thinking" || key == "signature" {
                        out.insert(key.clone(), Value::String(REDACTED.into()));
                    } else {
                        out.insert(key.clone(), redact_thinking_in_json(entry));
                    }
                }
                return Value::Object(out);
            }
            let mut out = Map::new();
            for (key, entry) in map {
                out.insert(key.clone(), redact_thinking_in_json(entry));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_thinking_in_json).collect()),
        other => other.clone(),
    }
}
