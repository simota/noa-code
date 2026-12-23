use super::*;
use crate::read::READ_DEFAULT_TOKENS;

#[tokio::test]
async fn read_numbers_lines_and_pages() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let out = Read::default()
        .run(
            json!({"path": "a.txt", "offset": 2, "limit": 1}),
            &cx(dir.path()),
        )
        .await;
    assert_eq!(
        out,
        ToolOutput::ok("2\ttwo\n[lines 2-2 of 3; pass offset to read more]\n").with_response(
            json!({
                "type":"text","file":{"filePath":dir.path().join("a.txt").canonicalize().unwrap(),
                "content":"two","startLine":2,"numLines":1,"totalLines":3}
            })
        )
    );
}

#[tokio::test]
async fn read_pdf_rejects_a_range_larger_than_twenty_pages() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.pdf"), b"%PDF-1.4\n").unwrap();
    let output = Read::default()
        .run(json!({"path":"sample.pdf","pages":"1-21"}), &cx(dir.path()))
        .await;
    assert!(output.is_error);
    assert!(
        output.content.contains("at most 20 pages"),
        "{}",
        output.content
    );
}

#[tokio::test]
async fn read_returns_the_image_and_sdk_response_for_an_authorized_file() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\xe8pQ\x02\x00\x02F\x00\xef\x8aX\xfa\x9e\x00\x00\x00\x00IEND\xaeB\x60\x82";
    let expected = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGPocFECAAJGAO+KWPqeAAAAAElFTkSuQmCC";
    std::fs::write(dir.path().join("sample.PNG"), bytes).unwrap();
    let output = Read::default()
        .run(json!({"path":"sample.PNG"}), &cx(dir.path()))
        .await;
    assert!(!output.is_error, "{}", output.content);
    assert_eq!(
        output.parts.as_ref(),
        &[noa_code_core::ToolResultPart::Image(
            noa_code_core::Image::from_base64("image/png", expected).unwrap(),
        )]
    );
    let noa_code_core::ToolDisposition::Completed(Some(response)) = output.disposition else {
        panic!("expected an image response");
    };
    assert_eq!(response["type"], "image");
    assert_eq!(response["file"]["base64"], expected);
    assert_eq!(response["file"]["type"], "image/png");
    assert_eq!(response["file"]["originalSize"], bytes.len());
}

#[tokio::test]
async fn read_image_applies_file_permissions_before_returning_visual_content() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::write(cwd.join("sample.png"), b"invalid fixture").unwrap();
    let settings = json!({"permissions":{"deny":["Read(./sample.png)"]}});
    let mut rules = PermissionRules::default();
    rules
        .add_settings(&cwd, &cwd, true, settings.as_object().unwrap())
        .unwrap();
    let tool = Read(
        Reader {
            rules: Arc::new(rules),
            approve: |_| true,
        },
        None,
    );
    let output = tool.run(json!({"path":"sample.png"}), &cx(&cwd)).await;
    assert_eq!(output.disposition, noa_code_core::ToolDisposition::Rejected);
    assert!(output.parts.is_empty());
}

#[tokio::test]
async fn read_rejects_a_webp_extension_on_plain_text() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.webp"), "not an image").unwrap();
    let output = Read::default()
        .run(json!({"path":"sample.webp"}), &cx(dir.path()))
        .await;
    assert!(
        output
            .content
            .contains("File is not a valid image/webp image.")
    );
    assert!(output.parts.is_empty());
    assert!(output.is_error);
}

#[tokio::test]
async fn read_past_the_end_says_where_the_file_ends() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(dir.path().join("empty.txt"), "").unwrap();
    for offset in [4, 50] {
        let out = Read::default()
            .run(json!({"path": "a.txt", "offset": offset}), &cx(dir.path()))
            .await;
        assert_eq!(
            out,
            ToolOutput::error(format!(
                "offset {offset} is past the end of the file, which has 3 lines"
            ))
        );
    }
    assert_eq!(
        Read::default()
            .run(json!({"path": "a.txt", "offset": 3}), &cx(dir.path()))
            .await,
        ToolOutput::ok("3\tthree\n").with_response(json!({
            "type":"text","file":{"filePath":dir.path().join("a.txt").canonicalize().unwrap(),
            "content":"three","startLine":3,"numLines":1,"totalLines":3}
        }))
    );
    assert_eq!(
        Read::default()
            .run(json!({"path": "empty.txt"}), &cx(dir.path()))
            .await,
        ToolOutput::ok("").with_response(json!({
            "type":"text","file":{"filePath":dir.path().join("empty.txt").canonicalize().unwrap(),
            "content":"","startLine":1,"numLines":0,"totalLines":0}
        }))
    );
}

#[tokio::test]
async fn read_marks_a_token_capped_whole_file_and_rejects_an_oversized_range() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    let text = format!("{}\n", "x".repeat(99)).repeat(1800);
    std::fs::write(&path, text).unwrap();
    let read = Read::default();
    let output = read.run(json!({"path":path}), &cx(dir.path())).await;
    let noa_code_core::ToolDisposition::Completed(Some(data)) = output.disposition else {
        panic!("Read failed: {}", output.content);
    };
    assert_eq!(data["file"]["truncatedByTokenCap"], true);
    assert_eq!(data["file"]["totalLines"], 1800);
    assert!(output.content.contains("PARTIAL view"));
    let range = read
        .run(
            json!({"path":path,"offset":1,"limit":1800}),
            &cx(dir.path()),
        )
        .await;
    assert!(
        range.is_error && range.content.contains("offset and limit"),
        "{}",
        range.content
    );
}

#[tokio::test]
async fn allow_large_can_return_a_complete_text_above_the_default_file_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    let text = format!("{}\n", "x".repeat(79)).repeat(3500);
    std::fs::write(&path, &text).unwrap();
    let read = Read::default();
    let output = read.run(json!({"path":path}), &cx(dir.path())).await;
    assert!(
        output.is_error && output.content.contains("256 KiB"),
        "{}",
        output.content
    );
    let output = read
        .run(json!({"path":path,"allow_large":true}), &cx(dir.path()))
        .await;
    let noa_code_core::ToolDisposition::Completed(Some(data)) = output.disposition else {
        panic!("Read failed: {}", output.content);
    };
    assert_eq!(data["file"]["content"], text.trim_end_matches('\n'));
    assert_eq!(data["file"]["numLines"], 3500);
    assert!(data["file"].get("truncatedByTokenCap").is_none());
    assert!(
        output
            .content
            .ends_with(&format!("3500\t{}\n", "x".repeat(79)))
    );
}

#[tokio::test]
async fn allow_large_uses_the_remaining_room_for_reads_in_the_same_batch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "1234567890\nabcdefghij\n").unwrap();
    let state = ReadState::default();
    state.set_read_context_tokens(Some(5));
    let read = Read::default();
    with_read_state(Some(state), async {
        let whole = read
            .run(json!({"path":path,"allow_large":true}), &cx(dir.path()))
            .await;
        assert!(whole.is_error && whole.content.contains("token budget"));
        let first = read
            .run(
                json!({"path":path,"limit":1,"allow_large":true}),
                &cx(dir.path()),
            )
            .await;
        assert!(!first.is_error && first.content.starts_with("1\t1234567890\n"));
        let last = read
            .run(
                json!({"path":path,"offset":2,"limit":1,"allow_large":true}),
                &cx(dir.path()),
            )
            .await;
        assert!(last.is_error && last.content.contains("token budget"));
    })
    .await;
}

#[tokio::test]
async fn read_pages_through_a_large_file_within_its_output_limit() {
    let dir = tempfile::tempdir().unwrap();
    let text: String = (1..=3000)
        .map(|number| format!("{number:05} {}\n", "r".repeat(94)))
        .collect();
    std::fs::write(dir.path().join("big.txt"), text).unwrap();
    let mut offset = 1;
    let mut seen = Vec::new();
    loop {
        let out = Read::default()
            .run(
                json!({"path": "big.txt", "offset": offset, "limit": 500}),
                &cx(dir.path()),
            )
            .await;
        assert!(!out.is_error);
        assert!(out.content.len() <= READ_DEFAULT_TOKENS * 4 + 200);
        for line in out.content.lines().filter(|line| !line.starts_with('[')) {
            let (number, text) = line.split_once('\t').unwrap();
            assert_eq!(text, format!("{number:0>5} {}", "r".repeat(94)));
            seen.push(number.parse::<usize>().unwrap());
        }
        let Some(next) = out
            .content
            .lines()
            .last()
            .and_then(|notice| notice.strip_prefix("[lines "))
            .map(|_| seen.len() + 1)
        else {
            break;
        };
        offset = next;
    }
    assert_eq!(seen, (1..=3000).collect::<Vec<_>>());
}

#[tokio::test]
async fn read_ranges_reject_overlong_selected_lines_but_can_skip_them() {
    use noa_code_core::ToolDisposition;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.txt");
    let read = Read::default();
    let utf8: fn(&str) -> Vec<u8> = |text| text.as_bytes().to_vec();
    let utf16: fn(&str) -> Vec<u8> = |text| {
        [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    };
    for (alignment, encode) in [(1, utf8), (2, utf16)] {
        let line = format!("{}😀\r\n", "x".repeat(2 * 1024 * 1024 - alignment));
        let contents = format!("{line}selected 😀\r\nlast\r");
        std::fs::write(&path, encode(&contents)).unwrap();
        let oversized = read
            .run(json!({"path":path,"offset":1,"limit":1}), &cx(dir.path()))
            .await;
        assert!(oversized.is_error && oversized.content.contains("token budget"));
        let tail = read
            .run(json!({"path":path,"offset":2,"limit":2}), &cx(dir.path()))
            .await;
        let ToolDisposition::Completed(Some(data)) = tail.disposition else {
            panic!("Read failed: {}", tail.content);
        };
        assert_eq!(tail.content, "2\tselected 😀\n3\tlast\r\n");
        assert_eq!(data["file"]["totalLines"], 3);
        assert_eq!(data["file"]["numLines"], 2);
        assert_eq!(data["file"]["content"], "selected 😀\nlast\r");
    }
}

#[tokio::test]
async fn read_shortens_a_very_long_line_and_says_how_to_get_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("min.js"),
        format!("{}\nend\n", "é".repeat(10_000)),
    )
    .unwrap();
    let out = Read::default()
        .run(json!({"path": "min.js"}), &cx(dir.path()))
        .await;
    assert!(!out.is_error);
    let (first, rest) = out.content.split_once('\n').unwrap();
    assert!(first.starts_with(&format!("1\t{}", "é".repeat(READ_MAX_LINE_CHARS))));
    assert!(first.contains("line 1 has 10000 characters; this shows the first 4000"));
    assert!(first.contains("cut -c 4001-8000"));
    assert_eq!(rest, "2\tend\n");
}

#[test]
fn streamed_line_count_agrees_with_lines() {
    for text in [
        "",
        "\n",
        "\n\n",
        "a",
        "a\n",
        "a\nb",
        "a\r\nb\r\n",
        "\r",
        "\r\n",
        "a\n\nb",
        "é\n日本",
    ] {
        let mut page = read_page::ReadPage::new(1, usize::MAX, 100_000, true, true);
        for (index, character) in text.char_indices() {
            page.push(&text[index..index + character.len_utf8()]);
        }
        page.finish();
        assert_eq!(page.total_lines, text.lines().count(), "{text:?}");
        assert!(page.file_lines.iter().map(String::as_str).eq(text.lines()));
    }
    let long = "line\n".repeat(1_000) + "end";
    let mut page = read_page::ReadPage::new(1, usize::MAX, 100_000, true, true);
    page.push(&long);
    page.finish();
    assert_eq!(page.total_lines, long.lines().count());
}

#[test]
fn streamed_ranges_skip_the_same_lines_as_lines() {
    let long: String = (0..2_000).map(|n| format!("{n}\r\n")).collect();
    for text in [
        "",
        "\n",
        "a",
        "a\n",
        "a\nb",
        "a\r\nb\r\n",
        "\n\n\n",
        "é\n日本\n",
        &long,
    ] {
        for skip in 0..text.lines().count() + 3 {
            let mut page = read_page::ReadPage::new(skip + 1, usize::MAX, 100_000, false, true);
            page.push(text);
            page.finish();
            assert!(
                page.file_lines
                    .iter()
                    .map(String::as_str)
                    .eq(text.lines().skip(skip)),
                "{text:?} skip {skip}"
            );
        }
    }
}
