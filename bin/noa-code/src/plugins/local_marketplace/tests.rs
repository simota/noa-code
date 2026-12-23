use super::marketplace_plugin_path;

#[test]
fn validates_and_normalizes_catalog_paths() {
    for (source, parent, expected) in [
        ("format.v2", Some("packages///"), "./packages/format.v2"),
        (
            "format.v2",
            Some("./packages/tool"),
            "./packages/tool/format.v2",
        ),
        ("format.v2", Some("././"), "./format.v2"),
        ("./explicit", Some("../outside"), "./explicit"),
        (".", None, "."),
    ] {
        assert_eq!(marketplace_plugin_path(source, parent).unwrap(), expected);
    }
    for (source, parent) in [
        ("format.v2", None),
        ("format.v2", Some("packages//tool")),
        ("format.v2", Some("./packages/./tool")),
        ("format.v2", Some("/outside")),
        ("format.v2", Some("../outside")),
        ("format.v2", Some("C:/outside")),
        ("team/format", Some("packages")),
        ("format..v2", Some("packages")),
        (".hidden", Some("packages")),
    ] {
        assert!(
            marketplace_plugin_path(source, parent).is_err(),
            "{source:?} {parent:?}"
        );
    }
}
