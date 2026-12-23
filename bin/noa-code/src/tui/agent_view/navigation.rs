use super::*;

pub(super) type InventoryCache = Option<(PathBuf, completion::QueryKind, completion::Inventory)>;

pub(super) fn refresh_suggestions(
    view: &mut View,
    cache: &mut InventoryCache,
    query: Option<completion::Query>,
    (target, filtering): (&Path, bool),
    load: impl FnOnce(completion::QueryKind) -> Result<completion::Inventory, String>,
) {
    if let Some(query) = query {
        if cache
            .as_ref()
            .is_none_or(|(path, kind, _)| path != target || *kind != query.kind)
        {
            let inventory = load(query.kind).unwrap_or_else(|error| {
                view.message = error;
                Default::default()
            });
            *cache = Some((target.to_owned(), query.kind, inventory));
            view.suggestions = None;
        }
        if view
            .suggestions
            .as_ref()
            .is_none_or(|list| list.query != query)
        {
            let (_, _, inventory) = cache.as_ref().expect("dispatch completions");
            view.suggestions = Some(completion::Suggestions::new(query, inventory));
        }
    } else if view.peek
        || view.rename.is_some()
        || filtering
        || cache.as_ref().is_none_or(|(path, _, _)| path != target)
        || view
            .suggestions
            .as_ref()
            .is_none_or(|list| !list.remains_visible_in_vim(&view.draft))
    {
        *cache = None;
        view.suggestions = None;
    }
}

pub(super) fn moved_selection<'a>(
    lines: &[Line<'a>],
    (selected, focus): (Option<usize>, Option<Line<'a>>),
    code: KeyCode,
    page: usize,
    sessions_only: bool,
) -> Option<Line<'a>> {
    let index = match (code, selected) {
        (_, None) => lines
            .iter()
            .position(|line| line.row().is_some())
            .unwrap_or(0),
        (KeyCode::Up, Some(index)) => index.saturating_sub(1),
        (KeyCode::PageUp, Some(index)) => index.saturating_sub(page),
        (KeyCode::PageDown, Some(index)) => index + page,
        (_, Some(index)) => index + 1,
    };
    let index = index.min(lines.len().saturating_sub(1));
    let next = if sessions_only {
        let direction_up = selected.is_some_and(|from| index < from);
        let candidate = if direction_up {
            lines
                .get(..=index)
                .and_then(|lines| lines.iter().rev().find(|line| line.row().is_some()))
                .or_else(|| lines.iter().find(|line| line.row().is_some()))
        } else {
            lines
                .get(index..)
                .and_then(|lines| lines.iter().find(|line| line.row().is_some()))
        };
        candidate.or(focus.as_ref())
    } else {
        lines.get(index)
    };
    next.copied()
}
