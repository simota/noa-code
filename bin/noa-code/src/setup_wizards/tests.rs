use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::Mutex;

use serde_json::{Value, json};

use super::configure::configure;
use super::live::{Live, save};
use super::*;
use crate::providers::gateway_value;
use crate::settings;

#[derive(Default)]
struct Script {
    choices: VecDeque<Option<usize>>,
    answers: VecDeque<&'static str>,
    secrets: VecDeque<&'static str>,
    menus: Vec<(String, Vec<String>, usize)>,
    questions: Vec<(String, Option<String>)>,
    said: Vec<String>,
}

impl Prompts for Script {
    fn choose(
        &mut self,
        title: &str,
        options: &[String],
        selected: usize,
    ) -> io::Result<Option<usize>> {
        self.menus
            .push((title.to_owned(), options.to_vec(), selected));
        Ok(self.choices.pop_front().expect("scripted menu choice"))
    }

    fn ask(&mut self, question: &str, default: Option<&str>) -> io::Result<Option<String>> {
        self.questions
            .push((question.to_owned(), default.map(str::to_owned)));
        let answer = self.answers.pop_front().expect("scripted answer");
        Ok(Some(match default {
            Some(default) if answer.is_empty() => default.to_owned(),
            _ => answer.to_owned(),
        }))
    }

    fn ask_secret(&mut self, question: &str) -> io::Result<Option<String>> {
        self.questions.push((question.to_owned(), None));
        Ok(Some(
            self.secrets
                .pop_front()
                .expect("scripted secret")
                .to_owned(),
        ))
    }

    fn say(&mut self, text: &str) {
        self.said.push(text.to_owned());
    }
}

struct Fake {
    invocable: &'static [&'static str],
    credentials: Result<(), &'static str>,
    verified: Mutex<Vec<GatewaySettings>>,
    probed: Mutex<Vec<String>>,
}

impl Fake {
    fn new(invocable: &'static [&'static str]) -> Self {
        Self {
            invocable,
            credentials: Ok(()),
            verified: Mutex::default(),
            probed: Mutex::default(),
        }
    }
}

impl Checks for Fake {
    async fn credentials(&self, config: &GatewaySettings) -> Result<(), String> {
        self.verified.lock().unwrap().push(config.clone());
        self.credentials.map_err(str::to_owned)
    }

    async fn models(&self, _: &GatewaySettings, models: &[String]) -> Result<Vec<bool>, String> {
        self.probed.lock().unwrap().extend(models.iter().cloned());
        Ok(models
            .iter()
            .map(|model| self.invocable.contains(&model.as_str()))
            .collect())
    }
}

fn gateway(environment: Value) -> GatewaySettings {
    let mut config = GatewaySettings::default();
    config.merge(
        json!({ "env": environment }).as_object().unwrap(),
        false,
        true,
    );
    config
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn set(key: &'static str, value: &str) -> (&'static str, Option<String>) {
    (key, Some(value.to_owned()))
}

#[tokio::test]
async fn bedrock_wizard_picks_a_profile_region_and_verified_pins() {
    let directory = noa_code_tools::tempdir().unwrap();
    let root = directory.path();
    std::fs::write(
        root.join("config"),
        "[default]\nregion = us-west-2\n[profile dev]\n[sso-session corp]\n",
    )
    .unwrap();
    std::fs::write(root.join("credentials"), "[ci]\n[dev]\n").unwrap();
    let current = Current {
        gateway: gateway(json!({
            "AWS_REGION": "",
            "AWS_DEFAULT_REGION": "",
            "AWS_CONFIG_FILE": root.join("config"),
            "AWS_SHARED_CREDENTIALS_FILE": root.join("credentials"),
        })),
        pins: [
            Some("eu.anthropic.claude-opus-5".into()),
            None,
            Some("fixture-haiku".into()),
        ],
    };
    let mut script = Script {
        choices: VecDeque::from([Some(1), Some(1), Some(1)]),
        answers: VecDeque::from(["not a region!", "eu-west-1"]),
        ..Script::default()
    };
    let checks = Fake::new(&[
        "eu.anthropic.claude-opus-5",
        "eu.anthropic.claude-opus-4-8",
        "eu.anthropic.claude-sonnet-4-5-20250929-v1:0",
    ]);
    let changes = configure(Platform::Bedrock, &current, &mut script, &checks)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        changes,
        [
            set("CLAUDE_CODE_USE_BEDROCK", "1"),
            set(AWS_PROFILE, "dev"),
            (BEDROCK_API_KEY, None),
            (AWS_ACCESS_KEY, None),
            (AWS_SECRET_KEY, None),
            (AWS_SESSION_TOKEN, None),
            set("AWS_REGION", "eu-west-1"),
            set(
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                "eu.anthropic.claude-opus-4-8"
            ),
            set(
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "eu.anthropic.claude-sonnet-4-5-20250929-v1:0[1m]"
            ),
        ]
    );
    assert_eq!(
        script.menus[0].1,
        strings(&[
            "AWS profile: default",
            "AWS profile: dev",
            "AWS profile: ci",
            "Amazon Bedrock API key",
            "Access key and secret",
            "Use credentials already in my environment",
        ])
    );
    assert_eq!(
        script.questions,
        [
            ("AWS region".to_owned(), Some("us-east-1".to_owned())),
            ("AWS region".to_owned(), Some("us-east-1".to_owned())),
        ]
    );
    assert_eq!(
        script.menus[1],
        (
            "Pin the Opus model".to_owned(),
            strings(&[
                "eu.anthropic.claude-opus-5 (current)",
                "eu.anthropic.claude-opus-4-8",
                "Don't pin",
            ]),
            0
        )
    );
    assert_eq!(
        script.menus[2].1,
        strings(&[
            "eu.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "eu.anthropic.claude-sonnet-4-5-20250929-v1:0 with 1M context",
            "Don't pin",
        ])
    );
    assert_eq!(script.menus.len(), 3);
    assert!(
        script.said.contains(
            &"No Haiku model is available to this account; the Haiku pin is unchanged.".to_owned()
        ),
        "{:?}",
        script.said
    );
    let verified = checks.verified.lock().unwrap();
    assert_eq!(verified.len(), 1);
    assert_eq!(
        gateway_value(&verified[0], AWS_PROFILE).as_deref(),
        Some("dev")
    );
    assert_eq!(
        gateway_value(&verified[0], "AWS_REGION").as_deref(),
        Some("eu-west-1")
    );
    assert_eq!(
        checks.probed.lock().unwrap()[..4],
        strings(&[
            "eu.anthropic.claude-opus-5",
            "eu.anthropic.claude-opus-5-5",
            "eu.anthropic.claude-opus-4-8",
            "eu.anthropic.claude-opus-4-7",
        ])
    );

    let user = root.join("user");
    std::fs::create_dir(&user).unwrap();
    std::fs::write(
        user.join("settings.json"),
        json!({"model":"opus","env":{"AWS_PROFILE":"old","AWS_SESSION_TOKEN":"stale","KEEP":"1"}})
            .to_string(),
    )
    .unwrap();
    let path = save(&user, &changes).unwrap();
    let saved = settings::read_object(&path, &user).unwrap();
    assert_eq!(saved["model"], "opus");
    assert_eq!(
        Value::Object(saved["env"].as_object().unwrap().clone()),
        json!({
            "KEEP": "1",
            "CLAUDE_CODE_USE_BEDROCK": "1",
            "AWS_PROFILE": "dev",
            "AWS_REGION": "eu-west-1",
            "ANTHROPIC_DEFAULT_OPUS_MODEL": "eu.anthropic.claude-opus-4-8",
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "eu.anthropic.claude-sonnet-4-5-20250929-v1:0[1m]",
        })
    );
}

#[tokio::test]
async fn bedrock_api_key_skips_sts_and_keys_are_never_shown() {
    let directory = noa_code_tools::tempdir().unwrap();
    let current = Current {
        gateway: gateway(json!({
            "AWS_CONFIG_FILE": directory.path().join("absent"),
            "AWS_SHARED_CREDENTIALS_FILE": directory.path().join("absent"),
            "AWS_REGION": "us-west-2",
        })),
        pins: [None, None, None],
    };
    let mut script = Script {
        choices: VecDeque::from([Some(0)]),
        answers: VecDeque::from([""]),
        secrets: VecDeque::from(["fixture-bedrock-key"]),
        ..Script::default()
    };
    let checks = Fake::new(&[]);
    let changes = configure(Platform::Bedrock, &current, &mut script, &checks)
        .await
        .unwrap()
        .unwrap();
    assert!(checks.verified.lock().unwrap().is_empty());
    assert!(changes.contains(&set(BEDROCK_API_KEY, "fixture-bedrock-key")));
    assert!(changes.contains(&set("AWS_REGION", "us-west-2")));
    assert!(changes.contains(&(AWS_PROFILE, None)));
    assert_eq!(script.said.len(), 4);
    let shown = format!("{:?}{:?}{:?}", script.said, script.menus, script.questions);
    assert!(!shown.contains("fixture-bedrock-key"), "{shown}");

    let mut keys = Script {
        choices: VecDeque::from([Some(1)]),
        answers: VecDeque::from(["AKIDFIXTURE", ""]),
        secrets: VecDeque::from(["fixture-secret", ""]),
        ..Script::default()
    };
    let mut rejecting = Fake::new(&[]);
    rejecting.credentials = Err("denied");
    assert_eq!(
        configure(Platform::Bedrock, &current, &mut keys, &rejecting)
            .await
            .unwrap_err(),
        "Cannot verify the AWS credentials: denied"
    );
    {
        let verified = rejecting.verified.lock().unwrap();
        assert_eq!(
            gateway_value(&verified[0], AWS_SECRET_KEY).as_deref(),
            Some("fixture-secret")
        );
        assert_eq!(verified[0].value(AWS_SESSION_TOKEN), None);
    }

    let mut cancelled = Script {
        choices: VecDeque::from([None]),
        ..Script::default()
    };
    assert_eq!(
        configure(Platform::Bedrock, &current, &mut cancelled, &Fake::new(&[]))
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn vertex_wizard_takes_a_key_file_project_region_and_starts_from_current_pins() {
    let directory = noa_code_tools::tempdir().unwrap();
    let invalid = directory.path().join("invalid.json");
    std::fs::write(&invalid, "{\"type\":\"authorized_user\"}").unwrap();
    let key = directory.path().join("key.json");
    std::fs::write(&key, "{\"type\":\"service_account\"}").unwrap();
    let current = Current {
        gateway: gateway(json!({"GOOGLE_CLOUD_PROJECT": "fallback-project"})),
        pins: [None, Some("claude-sonnet-4-6[1m]".into()), None],
    };
    let invalid = invalid.to_string_lossy().into_owned().leak();
    let key_text = key.to_string_lossy().into_owned().leak();
    let mut script = Script {
        choices: VecDeque::from([Some(1), Some(0), Some(3), Some(0)]),
        answers: VecDeque::from([&*invalid, &*key_text, "", "global"]),
        ..Script::default()
    };
    let checks = Fake::new(&[
        "claude-opus-5-5",
        "claude-sonnet-4-6",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ]);
    let changes = configure(Platform::Vertex, &current, &mut script, &checks)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        changes,
        [
            set("CLAUDE_CODE_USE_VERTEX", "1"),
            set(
                GOOGLE_KEY_FILE,
                &key.canonicalize().unwrap().to_string_lossy()
            ),
            set(VERTEX_PROJECT, "fallback-project"),
            set("CLOUD_ML_REGION", "global"),
            set("ANTHROPIC_DEFAULT_OPUS_MODEL", "claude-opus-5-5"),
            ("ANTHROPIC_DEFAULT_SONNET_MODEL", None),
            set("ANTHROPIC_DEFAULT_HAIKU_MODEL", "claude-haiku-5-5"),
        ]
    );
    assert!(checks.verified.lock().unwrap().is_empty());
    assert_eq!(
        script.said[0],
        format!("{invalid} is not a readable service account key file.")
    );
    assert_eq!(
        script.questions[2..],
        [
            (
                "Google Cloud project ID".to_owned(),
                Some("fallback-project".to_owned())
            ),
            ("Region".to_owned(), Some("us-east5".to_owned())),
        ]
    );
    assert_eq!(
        script.menus[2],
        (
            "Pin the Sonnet model".to_owned(),
            strings(&[
                "claude-sonnet-4-6",
                "claude-sonnet-4-6 with 1M context (current)",
                "claude-sonnet-5-5",
                "Don't pin",
            ]),
            1
        )
    );
}

fn vertex_reply(socket: &mut std::net::TcpStream, reply: &str) {
    let mut request = Vec::new();
    let mut chunk = [0u8; 8192];
    while let Ok(read) = socket.read(&mut chunk) {
        request.extend_from_slice(&chunk[..read]);
        let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |value| value.trim().parse().unwrap());
        if request.len() >= end + 4 + length {
            break;
        }
    }
    let _ = socket.write_all(reply.as_bytes());
}

fn response(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn live_checks_probe_each_model_and_stop_on_other_errors() {
    let events: String = [
        json!({"type":"message_start","message":{"usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|event| {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
    })
    .collect();
    let refusal = json!({"error":{"code":404,"status":"NOT_FOUND","message":"Publisher Model `projects/fixture/locations/global/publishers/anthropic/models/claude-opus-5` was not found or your project does not have access to it."}}).to_string();
    let invalid =
        json!({"error":{"code":400,"status":"INVALID_ARGUMENT","message":"fixture failure"}})
            .to_string();
    let replies = vec![
        response("200 OK", "text/event-stream", &events),
        response("404 Not Found", "application/json", &refusal),
        response("400 Bad Request", "application/json", &invalid),
    ];
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let paths = std::thread::spawn(move || {
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            vertex_reply(&mut socket, &reply);
        }
    });
    let config = gateway(json!({
        "CLAUDE_CODE_USE_VERTEX": "1",
        "CLAUDE_CODE_SKIP_VERTEX_AUTH": "1",
        "ANTHROPIC_VERTEX_BASE_URL": base,
        "ANTHROPIC_VERTEX_PROJECT_ID": "fixture",
        "CLOUD_ML_REGION": "global",
    }));
    let settings = Settings::default();
    let live = Live {
        settings: &settings,
    };
    assert_eq!(
        live.models(&config, &strings(&["claude-opus-5-5", "claude-opus-5"]))
            .await
            .unwrap(),
        [true, false]
    );
    let error = live
        .models(&config, &strings(&["claude-opus-4-8"]))
        .await
        .unwrap_err();
    assert!(
        error.starts_with("Cannot check claude-opus-4-8: "),
        "{error}"
    );
    paths.join().unwrap();
}

#[test]
fn setup_commands_are_listed_once_their_platform_is_selected() {
    assert!(listed_by(|_| None).is_empty());
    assert_eq!(
        listed_by(|key| (key == "CLAUDE_CODE_USE_VERTEX").then(|| "1".into())),
        ["/setup-vertex"]
    );
    assert_eq!(
        listed_by(|key| key.starts_with("CLAUDE_CODE_USE_").then(|| "true".into())),
        NAMES
    );
    assert_eq!(command("/setup-bedrock"), Some(Platform::Bedrock));
    assert_eq!(command("/setup-vertex now"), Some(Platform::Vertex));
    assert_eq!(command("/setup"), None);
    assert_eq!(
        headless(Platform::Bedrock),
        "/setup-bedrock isn't available in this environment."
    );
}
