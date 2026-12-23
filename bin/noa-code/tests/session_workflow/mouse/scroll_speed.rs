use super::support::renderer_mouse_fixture;

#[test]
fn terminal_renderer_mouse_applies_the_configured_scroll_speed() {
    renderer_mouse_fixture(false, false, "20", 5, "ab界Xcd");
}
