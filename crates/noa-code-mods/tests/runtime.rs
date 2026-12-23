use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use noa_code_mods::{ModSpec, Runtime, Tier};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Recorder {
    calls: Arc<Mutex<Vec<(String, String, Value)>>>,
    lines: Arc<Mutex<Vec<String>>>,
}

impl noa_code_mods::Host for Recorder {
    fn call(&mut self, plugin: &str, method: &str, arguments: Value) -> Result<Value, String> {
        self.calls
            .lock()
            .unwrap()
            .push((plugin.into(), method.into(), arguments.clone()));
        match method {
            "ui.invalidate" => Ok(json!(format!(
                "invalidated {}",
                arguments["event"].as_str().unwrap()
            ))),
            _ => Err(format!("{method} is not available")),
        }
    }

    fn debug(&mut self, line: &str) {
        self.lines.lock().unwrap().push(line.into());
    }
}

fn plugin(root: &Path, name: &str, files: &[(&str, &str)]) -> ModSpec {
    let directory = root.join(name);
    for (path, text) in files {
        let path = directory.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let directory = directory.canonicalize().unwrap();
    ModSpec {
        id: format!("{name}@team"),
        name: name.into(),
        tier: Tier::User,
        module: directory.join(files[0].0),
        root: directory,
        source: None,
        options: json!({}),
    }
}

fn tagging(root: &Path, name: &str) -> ModSpec {
    plugin(
        root,
        name,
        &[(
            "hooks/register.js",
            &format!(
                "export function register(on) {{\n  on('prompt.submit', async ($, e, next) => {{\n    const result = await next({{ ...e, text: e.text + ' {name}' }})\n    return {{ seen: [...(result.seen ?? []), '{name}'] }}\n  }})\n}}\n"
            ),
        )],
    )
}

#[test]
fn hooks_form_one_chain_in_the_order_the_mods_were_given() {
    let root = tempfile::tempdir().unwrap();
    let specs = ["first", "second", "third"].map(|name| tagging(root.path(), name));
    let (runtime, report) = Runtime::start(specs.to_vec(), Box::new(Recorder::default()));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert!(runtime.handles("prompt.submit"));
    assert!(!runtime.handles("session.start"));
    let outcome = runtime
        .emit("prompt.submit", json!({"text":"hi"}), json!({}))
        .wait();
    assert_eq!(
        outcome.passed,
        Some(json!({"text":"hi first second third"}))
    );
    assert_eq!(outcome.result, json!({"seen":["third","second","first"]}));
}

#[test]
fn an_answer_without_next_stops_the_chain() {
    let root = tempfile::tempdir().unwrap();
    let dropper = plugin(
        root.path(),
        "dropper",
        &[(
            "hooks/register.js",
            "export function register(on) {\n  on('prompt.submit', { text: /^secret/ }, async () => ({ drop: 'kept private' }))\n}\n",
        )],
    );
    let after = tagging(root.path(), "after");
    let (runtime, _) = Runtime::start(vec![dropper, after], Box::new(Recorder::default()));
    let dropped = runtime
        .emit("prompt.submit", json!({"text":"secret plan"}), json!({}))
        .wait();
    assert_eq!(dropped.passed, None);
    assert_eq!(dropped.result, json!({"drop":"kept private"}));
    let kept = runtime
        .emit("prompt.submit", json!({"text":"public"}), json!({}))
        .wait();
    assert_eq!(kept.passed, Some(json!({"text":"public after"})));
}

#[test]
fn a_failing_hook_is_skipped_and_logged() {
    let root = tempfile::tempdir().unwrap();
    let broken = plugin(
        root.path(),
        "broken",
        &[(
            "hooks/register.js",
            "export function register(on) {\n  on('prompt.submit', async () => { throw new Error('boom') })\n}\n",
        )],
    );
    let host = Recorder::default();
    let (runtime, _) = Runtime::start(vec![broken], Box::new(host.clone()));
    let outcome = runtime
        .emit("prompt.submit", json!({"text":"hi"}), json!({}))
        .wait();
    assert_eq!(outcome.passed, Some(json!({"text":"hi"})));
    assert!(
        host.lines
            .lock()
            .unwrap()
            .contains(&"broken: prompt.submit hook skipped: threw Error: boom".to_owned())
    );
}

#[test]
fn loading_reports_duplicate_hooks_and_modules_outside_the_plugin() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("outside.js"), "export const value = 1;\n").unwrap();
    let twice = plugin(
        root.path(),
        "twice",
        &[(
            "hooks/register.js",
            "export function register(on) {\n  on('session.start', async ($, e, next) => next(e))\n  on('session.start', async ($, e, next) => next(e))\n}\n",
        )],
    );
    let escaping = plugin(
        root.path(),
        "escaping",
        &[(
            "hooks/register.js",
            "import { value } from '../../outside.js'\nexport function register(on) {}\n",
        )],
    );
    let helper = plugin(
        root.path(),
        "helper",
        &[
            (
                "hooks/register.js",
                "import { tag } from './tag.js'\nexport function register(on) {\n  on('prompt.submit', async ($, e, next) => next({ ...e, text: tag(e.text) }))\n}\n",
            ),
            ("hooks/tag.js", "export const tag = (text) => `[${text}]`\n"),
        ],
    );
    let host = Recorder::default();
    let (runtime, report) = Runtime::start(vec![twice, escaping, helper], Box::new(host.clone()));
    let failures: Vec<_> = report
        .failures
        .iter()
        .map(|failure| (failure.id.as_str(), failure.error.as_str()))
        .collect();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert_eq!(failures[0].0, "twice@team");
    assert!(
        failures[0]
            .1
            .contains("on(\"session.start\") is registered twice without a matcher"),
        "{failures:?}"
    );
    assert_eq!(failures[1].0, "escaping@team");
    assert!(failures[1].1.contains("outside the plugin"), "{failures:?}");
    assert_eq!(report.loaded.len(), 1);
    assert_eq!(report.loaded[0].events, ["prompt.submit"]);
    assert!(host.lines.lock().unwrap().contains(
        &"hooks module helper@team loaded (worker, tier user); events: prompt.submit".to_owned()
    ));
    let outcome = runtime
        .emit("prompt.submit", json!({"text":"hi"}), json!({}))
        .wait();
    assert_eq!(outcome.passed, Some(json!({"text":"[hi]"})));
}

#[test]
fn a_render_reaches_only_its_own_mod_and_stamps_images() {
    let root = tempfile::tempdir().unwrap();
    let painter = |name: &str| {
        plugin(
            root.path(),
            name,
            &[(
                "hooks/register.js",
                &format!(
                    "export function register(on) {{\n  on('ui.render', {{ component: 'AbovePrompt' }}, async ($, e, next) => {{\n    const {{ Box, Text, Image }} = $.ui.resolve(e)\n    const label = await $.ui.invalidate('ui.render')\n    return Box({{ children: [Text({{ dimColor: true, children: [label] }}), Image({{ source: {{ png: 'AAAA' }}, columns: 2, rows: 1, alt: '{name}' }})] }})\n  }})\n}}\n"
                ),
            )],
        )
    };
    let host = Recorder::default();
    let (runtime, report) = Runtime::start(
        vec![painter("left"), painter("right")],
        Box::new(host.clone()),
    );
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let outcome = runtime
        .emit_to(
            "right",
            "ui.render",
            json!({"component":"AbovePrompt","props":{}}),
            json!({"type":"engine"}),
        )
        .wait();
    assert_eq!(
        outcome.result,
        json!({"type":"Box","props":{},"children":[
            {"type":"Text","props":{"dimColor":true},"children":["invalidated ui.render"]},
            {"type":"Image","props":{"source":{"png":"AAAA"},"columns":2,"rows":1,"alt":"right"},"image":{"plugin":"right"}}
        ]})
    );
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "right@team");
    let other = runtime
        .emit_to(
            "nobody",
            "ui.render",
            json!({"component":"AbovePrompt","props":{}}),
            json!({"type":"engine"}),
        )
        .wait();
    assert_eq!(other.result, json!({"type":"engine"}));
}

#[test]
fn a_built_in_source_loads_without_a_file() {
    let root = tempfile::tempdir().unwrap();
    let spec = ModSpec {
        id: "inline@builtin".into(),
        name: "inline".into(),
        tier: Tier::Builtin,
        root: root.path().join("absent"),
        module: root.path().join("absent/register.js"),
        source: Some(
            "export function register(on, options) {\n  on('session.start', async ($, e, next) => ({ greeting: options.greeting }))\n}\n"
                .into(),
        ),
        options: json!({"greeting":"hello"}),
    };
    let (runtime, report) = Runtime::start(vec![spec], Box::new(Recorder::default()));
    assert_eq!(report.loaded[0].tier, Tier::Builtin);
    let outcome = runtime.emit("session.start", json!({}), json!({})).wait();
    assert_eq!(outcome.result, json!({"greeting":"hello"}));
}

#[test]
fn typescript_hooks_share_versioned_state_with_tsx_renderers() {
    let root = tempfile::tempdir().unwrap();
    let counter = plugin(
        root.path(),
        "counter",
        &[
            (
                "hooks/register.ts",
                r#"
            import type { Register } from 'claude-code'
            import { update } from 'claude-code'
            import { count } from './state'
            export const register: Register = on => {
              on('prompt.submit', async ($, e, next) => {
                const n = await update($, count, (n: number) => n + 1)
                const stale = await $.state.set(count.ref, 99, { ifVersion: 0 })
                if (!stale.isSet) return next({ ...e, text: e.text + n })
              })
            }
        "#,
            ),
            (
                "hooks/state.ts",
                r#"
            import { atom } from 'claude-code'
            export const count = atom({ plugin: 'counter', key: 'n' } as const, 0)
        "#,
            ),
        ],
    );
    let view = plugin(
        root.path(),
        "view",
        &[(
            "hooks/register.tsx",
            r#"
        import { atom, derive, memberOf, read, update } from 'claude-code'
        const count = atom({ plugin: 'counter', key: 'n' }, 0)
        const doubled = derive([count], (n: number) => n * 2)
        const visits = atom({ plugin: 'view', key: 'visits' }, 0)
        const label = btoa(String.fromCharCode(...new TextEncoder().encode('あ')))
        export function register(on) {
          on('ui.render', async ($, e) => {
            const { Box, Text } = $.ui.resolve(e)
            const n = await update($, memberOf(visits, e), n => n + 1)
            const value = await read($, doubled)
            try { await $.state.set(count.ref, 5); return null } catch {}
            return <Box>{false && <Text/>}{[value, n].map(v => <Text key={v}>{label}{v}</Text>)}</Box>
          })
        }
    "#,
        )],
    );
    let (runtime, report) = Runtime::start(vec![counter, view], Box::new(Recorder::default()));
    assert!(report.failures.is_empty(), "{report:?}");
    for n in 1..=2 {
        let result = runtime
            .emit("prompt.submit", json!({"text":"go"}), json!({}))
            .wait();
        assert_eq!(result.passed, Some(json!({"text":format!("go{n}")})));
    }
    for (request, visits) in [("a", 1), ("a", 2), ("b", 1)] {
        let tree = runtime
            .emit_to("view", "ui.render", json!({"requestId":request}), json!({}))
            .wait()
            .result;
        assert_eq!(tree["type"], "Box");
        assert_eq!(tree["children"][0]["children"], json!(["44GC", 4]));
        assert_eq!(tree["children"][1]["children"], json!(["44GC", visits]));
    }
}

#[test]
fn typescript_errors_and_forbidden_imports_are_isolated() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("outside.ts"), "export const x = 1").unwrap();
    let bad = plugin(
        root.path(),
        "bad",
        &[("register.ts", "export const x: = 1")],
    );
    let escape = plugin(
        root.path(),
        "escape",
        &[(
            "register.tsx",
            "import '../outside'; export function register() {}",
        )],
    );
    let external = plugin(
        root.path(),
        "external",
        &[(
            "register.ts",
            "import 'node:fs'; export function register() {}",
        )],
    );
    let (_, report) = Runtime::start(
        vec![bad, escape, external, tagging(root.path(), "ok")],
        Box::new(Recorder::default()),
    );
    assert_eq!(report.loaded.len(), 1, "{report:?}");
    assert_eq!(report.failures.len(), 3);
    assert!(report.failures[0].error.contains("bad/register.ts"));
    assert!(report.failures[1].error.contains("outside the plugin"));
    assert!(report.failures[2].error.contains("cannot import"));
}
