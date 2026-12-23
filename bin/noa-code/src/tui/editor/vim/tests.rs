use super::*;
use noa_code_core::Image;
use std::time::Duration;

fn editor(text: &str) -> Editor {
    let mut editor = Editor::default();
    editor.vim.mode = Mode::Insert;
    editor.insert(text);
    editor
}

fn keys(editor: &mut Editor, sequence: &str) {
    let now = Instant::now();
    for ch in sequence.chars() {
        let code = match ch {
            '\x1b' => KeyCode::Esc,
            '\x7f' => KeyCode::Backspace,
            _ => KeyCode::Char(ch),
        };
        let layout = editor.layout(80);
        match editor.vim_key_at(KeyEvent::new(code, KeyModifiers::NONE), &layout, now) {
            VimKey::Pass(KeyEvent {
                code: KeyCode::Char(ch),
                ..
            }) => editor.insert_char(ch),
            VimKey::Pass(KeyEvent {
                code: KeyCode::Backspace,
                ..
            }) => editor.backspace(),
            VimKey::Handled => (),
            _ => panic!("unexpected Vim input for {ch:?}"),
        }
    }
}

fn text(editor: &Editor) -> String {
    editor.text().iter().collect()
}

#[test]
fn vim_dot_repeats_the_change_with_a_replacement_count() {
    let mut editor = editor("a b c d e f");
    keys(&mut editor, "\x1b02dw3.");
    assert_eq!(text(&editor), "f");
    keys(&mut editor, "u");
    assert_eq!(text(&editor), "c d e f");
}

#[test]
fn vim_dot_counts_the_current_word_even_when_it_is_one_character_long() {
    let mut editor = editor("a b c d e f");
    keys(&mut editor, "\x1b0cwok\x1bw3.");
    assert_eq!(text(&editor), "ok ok e f");
}

#[test]
fn vim_dot_keeps_the_width_of_a_replace_or_visual_edit() {
    let mut replace = editor("one two three");
    keys(&mut replace, "\x1b02rZw3.");
    assert_eq!(text(&replace), "ZZe ZZo three");
    let mut selection = editor("one two three four");
    keys(&mut selection, "\x1b0vld3.");
    assert_eq!(text(&selection), "two three four");
}

#[test]
fn vim_dot_replays_the_inserted_text_after_an_operator_as_one_undo_step() {
    let mut editor = editor("one two three");
    keys(&mut editor, "\x1b0cwyesz\x7f\x1bw.");
    assert_eq!(text(&editor), "yes yes three");
    keys(&mut editor, "u");
    assert_eq!(text(&editor), "yes two three");
}

#[test]
fn vim_dot_replays_the_visual_change_from_the_current_cursor() {
    let mut editor = editor("one two three");
    keys(&mut editor, "\x1b0vwd.");
    assert_eq!(text(&editor), "ree");
}

#[test]
fn vim_dot_replays_insert_and_put_after_navigation() {
    let mut insert = editor("one two three");
    keys(&mut insert, "\x1b0iNEW \x1bww.");
    assert_eq!(text(&insert), "NEW one NEW two three");
    let mut put = editor("cat dog fish");
    keys(&mut put, "\x1b0ywwp.");
    assert_eq!(text(&put), "cat dcat cat og fish");
}

#[test]
fn vim_dot_preserves_a_pasted_attachment_when_repeating_an_insertion() {
    let mut editor = editor("a b");
    keys(&mut editor, "\x1b0i");
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    editor.insert_image(image.clone()).unwrap();
    keys(&mut editor, "\x1bw.");
    let images: Vec<_> = editor
        .take_queued()
        .input_blocks()
        .into_iter()
        .filter_map(|block| {
            if let noa_code_core::Block::Image(image) = block {
                Some(image)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(images, [image.clone(), image]);
}

#[test]
fn vim_remap_only_consumes_the_adjacent_pair_before_the_deadline() {
    let mut editor = editor("abc");
    editor.vim.remaps = vec![['j', 'j']];
    let j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
    let now = Instant::now();
    let layout = editor.layout(80);
    editor.vim_key_at(j, &layout, now);
    let layout = editor.layout(80);
    editor.vim_key_at(j, &layout, now + Duration::from_secs(1));
    assert_eq!(text(&editor), "abcjj");
    assert_eq!(editor.vim_mode(), Some("INSERT"));
    editor.vim_key_at(j, &layout, now + Duration::from_millis(1200));
    assert_eq!(text(&editor), "abcj");
    assert_eq!(editor.vim_mode(), Some("NORMAL"));
    assert_eq!(editor.cursor(), 3);
}

#[test]
fn vim_visual_yank_and_linewise_put_follow_the_cursor() {
    let mut visual = editor("first second third");
    keys(&mut visual, "\x1b0vw");
    assert_eq!(visual.vim_visual_range(), Some(0..7));
    keys(&mut visual, "yp");
    assert_eq!(text(&visual), "ffirst sirst second third");
    let mut lines = editor("one\ntwo\nthree");
    keys(&mut lines, "\x1bggyyGp");
    assert_eq!(text(&lines), "one\ntwo\nthree\none");
    keys(&mut lines, "u");
    assert_eq!(text(&lines), "one\ntwo\nthree");
}

#[test]
fn vim_text_objects_and_bracket_motions_keep_nested_ranges() {
    let mut editor = editor("pre (outer(inner) after) post");
    keys(&mut editor, "\x1b0f(lci(ok\x1b");
    assert_eq!(text(&editor), "pre (ok) post");
    keys(&mut editor, "0f(d%");
    assert_eq!(text(&editor), "pre  post");
}

#[test]
fn vim_repeat_till_stops_before_an_adjacent_occurrence() {
    let mut editor = editor("a:b:c:");
    keys(&mut editor, "\x1b0t:;");
    assert_eq!(editor.cursor(), 0);
    keys(&mut editor, "x");
    assert_eq!(text(&editor), ":b:c:");
}

#[test]
fn vim_delete_and_put_keep_clipboard_chips_as_images() {
    let mut editor = editor("a ");
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    editor.insert_image(image.clone()).unwrap();
    editor.insert(" b");
    keys(&mut editor, "\x1b0w");
    assert_eq!(editor.cursor(), 2);
    keys(&mut editor, "x");
    assert!(!editor.has_images());
    keys(&mut editor, "P");
    assert_eq!(text(&editor), "a [Image #1] b");
    assert_eq!(
        editor.take_queued().input_blocks()[1],
        noa_code_core::Block::Image(image)
    );
}
