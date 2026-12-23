use std::path::Path;
use std::sync::Arc;

use crate::permissions;

pub(super) fn search_tree(
    root: &Path,
    requested: &Path,
    rules: Arc<permissions::PermissionRules>,
    skip_git_dir: bool,
) -> ignore::WalkBuilder {
    let mut walk = ignore::WalkBuilder::new(root);
    let has_restrictions = rules.has_read_restrictions();
    if !has_restrictions && !skip_git_dir {
        return walk;
    }
    let eval_scope = has_restrictions && rules.uses_eval_read_scope(requested, root);
    if eval_scope {
        walk.parents(false)
            .ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false);
    }
    let root = root.to_owned();
    let requested = requested.to_owned();
    walk.filter_entry(move |entry| {
        if entry.depth() == 0 && !eval_scope {
            return true;
        }
        if skip_git_dir
            && entry.file_name() == ".git"
            && entry.file_type().is_some_and(|file| file.is_dir())
        {
            return false;
        }
        if !has_restrictions {
            return true;
        }
        let Some(relative) = entry.path().strip_prefix(&root).ok() else {
            return false;
        };
        let directory = entry.file_type().is_some_and(|file| file.is_dir());
        let requested = requested.join(relative);
        if eval_scope {
            entry
                .path()
                .canonicalize()
                .is_ok_and(|path| path == entry.path())
                && rules.eval_read_access(&requested, entry.path(), directory)
                    == permissions::Access::Allow
        } else {
            rules.read_access(&requested, entry.path(), directory) != permissions::Access::Deny
        }
    });
    walk
}
