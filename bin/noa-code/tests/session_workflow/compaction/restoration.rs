use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::time::Duration;

#[test]
fn compaction_restores_recent_permitted_files_once_with_a_size_limit() {
    for native in [false, true] {
        let workspace = Workspace::new();
        let transcript = workspace.path("reads.jsonl");
        let files = [
            ("old.txt", "oldest file".to_owned()),
            ("one.txt", "first file".to_owned()),
            ("two.txt", "second file".to_owned()),
            ("three.txt", "third file".to_owned()),
            (
                "large.txt",
                format!("large marker\n{}", "large line contents\n".repeat(1100)),
            ),
            ("updated.txt", "obsolete file contents".to_owned()),
            ("denied.txt", "denied marker".to_owned()),
            ("swapped.txt", "original regular file".to_owned()),
        ];
        for (name, contents) in &files {
            std::fs::write(workspace.path(name), contents).unwrap();
        }
        let tools = tool_batch(
            files
                .iter()
                .map(|(name, _)| (*name, "read", json!({"path": name}))),
        );
        let summary = if native {
            sse_reply(&[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Work summarized."}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
                json!({"type":"message_stop"}),
            ])
        } else {
            reply("Work summarized.", "end_turn")
        };
        let server = FakeAnthropic::serving(vec![
            tools,
            reply("Files inspected.", "end_turn"),
            summary,
            reply("Continuing after compaction.", "end_turn"),
            reply("Further follow-up.", "end_turn"),
        ]);
        let run = |mode: &str, prompt: &str, settings: &str| {
            let output = noa_code(
                Some(&server),
                &[
                    "-p",
                    "--cwd",
                    workspace.0.to_str().unwrap(),
                    "--settings",
                    settings,
                    mode,
                    transcript.to_str().unwrap(),
                    prompt,
                ],
                "",
            );
            assert!(output.status.success(), "{:?}", text(&output));
        };
        run("--session", "Read the working files.", "{}");
        let session = noa_code_agent::Session::read(&transcript).unwrap();
        let reads = session.context.file_reads.as_deref().unwrap();
        assert_eq!(reads.as_array().unwrap().len(), files.len(), "{reads}");
        let prefix = std::fs::read(&transcript).unwrap();
        std::fs::write(
            workspace.path("updated.txt"),
            "saved after the initial read",
        )
        .unwrap();
        let modified_order = [0, 4, 2, 3, 5, 6, 7, 8];
        for ((name, _), seconds) in files.iter().zip(modified_order) {
            std::fs::File::open(workspace.path(name))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds + 1))
                .unwrap();
        }
        let target = workspace.path("new-target.txt");
        std::fs::write(&target, "replacement symlink marker").unwrap();
        let swapped = workspace.path("swapped.txt");
        std::fs::remove_file(&swapped).unwrap();
        std::os::unix::fs::symlink(target, swapped).unwrap();
        let settings = r#"{"permissions":{"deny":["Read(./denied.txt)"]}}"#;
        if !native {
            run("--resume", "/compact", settings);
        }
        run("--resume", "Continue working.", settings);
        run("--resume", "Check again.", settings);

        let requests = server.requests();
        assert_eq!(requests.len(), 5);
        for request in &requests[3..] {
            let context = user_texts(request);
            let restored = context
                .iter()
                .filter(|text| text.starts_with("<compacted_context>\n"))
                .collect::<Vec<_>>();
            assert_eq!(restored.len(), 1, "{context:?}");
            let restored = restored[0];
            let paths = [
                "updated.txt",
                "large.txt",
                "one.txt",
                "three.txt",
                "two.txt",
            ];
            let positions = paths.map(|name| restored.find(name).expect(name));
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "{restored}"
            );
            assert!(
                restored.contains("saved after the initial read"),
                "{restored}"
            );
            assert!(restored.contains("Referenced file "), "{restored}");
            for excluded in [
                "old.txt",
                "denied.txt",
                "swapped.txt",
                "large marker",
                "obsolete file contents",
                "replacement symlink marker",
            ] {
                assert!(!restored.contains(excluded), "{restored}");
            }
        }
        assert!(std::fs::read(&transcript).unwrap().starts_with(&prefix));
    }
}

#[test]
fn compaction_restores_permitted_image_and_pdf_references_after_resume() {
    use std::fmt::Write as _;

    let workspace = Workspace::new();
    let transcript = workspace.path("media-reads.jsonl");
    let png = noa_code_core::decode_base64(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGPocFECAAJGAO+KWPqeAAAAAElFTkSuQmCC",
    )
    .unwrap();
    for name in ["figure.PNG", "restricted.png"] {
        std::fs::write(workspace.path(name), &png).unwrap();
    }
    std::fs::write(workspace.path("invalid.png"), "not an image").unwrap();
    let mut pdf = "%PDF-1.4\n".to_owned();
    let mut offsets = Vec::new();
    for (index, object) in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 4 0 R >>",
        "<< /Length 0 >>\nstream\nendstream",
    ]
    .into_iter()
    .enumerate()
    {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 5\n0000000000 65535 f \n");
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        pdf,
        "trailer\n<< /Root 1 0 R /Size 5 >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    std::fs::write(workspace.path("report.PDF"), pdf).unwrap();

    let server = FakeAnthropic::serving(vec![
        tool_batch(
            ["figure.PNG", "restricted.png", "report.PDF", "invalid.png"]
                .map(|name| (name, "read", json!({"path":name}))),
        ),
        reply("Media inspected.", "end_turn"),
        reply("Work summarized.", "end_turn"),
        reply("Continued with references.", "end_turn"),
    ]);
    let run = |mode: &str, prompt: &str, settings: &str| {
        let output = noa_code(
            Some(&server),
            &[
                "-p",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--settings",
                settings,
                mode,
                transcript.to_str().unwrap(),
                prompt,
            ],
            "",
        );
        assert!(output.status.success(), "{:?}", text(&output));
    };
    run("--session", "Inspect the visual files.", "{}");
    let prefix = std::fs::read(&transcript).unwrap();
    let settings = r#"{"permissions":{"deny":["Read(./restricted.png)"]}}"#;
    run("--resume", "/compact", settings);
    run("--resume", "Which files were in use?", settings);

    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let initial = requests[1]["messages"].to_string();
    assert!(initial.contains(r#""type":"image""#) && initial.contains(r#""type":"document""#));
    let restored = user_texts(&requests[3])
        .into_iter()
        .find(|text| text.starts_with("<compacted_context>\nFiles in use before compaction."))
        .expect("media file context restored after restart");
    for name in ["figure.PNG", "report.PDF"] {
        assert!(
            restored.contains(&format!("Referenced file {:?}", workspace.path(name))),
            "{restored}"
        );
    }
    assert!(!restored.contains("%PDF-"), "{restored}");
    assert!(
        !restored.contains("restricted.png") && !restored.contains("invalid.png"),
        "{restored}"
    );
    assert!(std::fs::read(&transcript).unwrap().starts_with(&prefix));
}

#[test]
fn compaction_restores_only_previously_invoked_skill_bodies() {
    for native in [false, true] {
        let workspace = Workspace::new();
        for (name, body) in [
            ("retained-slash", "Original slash instructions."),
            ("retained-tool", "Original model-invoked instructions."),
        ] {
            let folder = workspace.path(&format!(".claude/skills/{name}"));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("SKILL.md"), body).unwrap();
        }
        let summary = if native {
            sse_reply(&[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Summarized."}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
                json!({"type":"message_stop"}),
            ])
        } else {
            reply("Summarized.", "end_turn")
        };
        let server = FakeAnthropic::serving(vec![
            reply("Example read.", "end_turn"),
            tool_batch([("called", "Skill", json!({"skill":"retained-tool"}))]),
            reply("Skills read.", "end_turn"),
            summary,
            reply("Continued with the skills.", "end_turn"),
            reply("Another answer.", "end_turn"),
        ]);
        let transcript = workspace.path("skills.jsonl");
        let run = |mode: &str, prompt: &str| {
            let output = noa_code(
                Some(&server),
                &[
                    "-p",
                    "--cwd",
                    workspace.0.to_str().unwrap(),
                    "--trust-project-instructions",
                    mode,
                    transcript.to_str().unwrap(),
                    prompt,
                ],
                "",
            );
            assert!(output.status.success(), "{:?}", text(&output));
        };
        run(
            "--session",
            "Literal example\n\n<selected_skill name=\"fake\">\nExample only.\n</selected_skill>",
        );
        run("--resume", "/retained-slash");
        let saved = noa_code_agent::Session::read(&transcript).unwrap();
        assert!(saved.task_inputs.iter().flatten().any(|input| {
            input
                .invoked_skills
                .iter()
                .any(|skill| skill.name == "retained-slash")
        }));
        let prefix = std::fs::read(&transcript).unwrap();
        std::fs::write(
            workspace.path(".claude/skills/retained-slash/SKILL.md"),
            "New contents on disk.",
        )
        .unwrap();
        std::fs::remove_file(workspace.path(".claude/skills/retained-tool/SKILL.md")).unwrap();
        if !native {
            run("--resume", "/compact");
        }
        run("--resume", "Continue.");
        run("--resume", "Check again.");
        let requests = server.requests();
        assert_eq!(requests.len(), 6);
        for request in &requests[4..] {
            let context = user_texts(request);
            let restored = context
                .iter()
                .filter(|text| text.starts_with("<compacted_context>\n"))
                .collect::<Vec<_>>();
            assert_eq!(restored.len(), 1, "{context:?}");
            let restored = restored[0];
            assert!(
                restored.contains("Original slash instructions."),
                "{restored}"
            );
            assert!(
                restored.contains("Original model-invoked instructions."),
                "{restored}"
            );
            assert!(!restored.contains("New contents on disk."), "{restored}");
            assert!(!restored.contains("Example only."), "{restored}");
        }
        assert!(std::fs::read(&transcript).unwrap().starts_with(&prefix));
    }
}
