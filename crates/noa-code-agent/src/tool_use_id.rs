use std::cell::RefCell;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;

thread_local! {
    static TOOL_USE_ID: RefCell<Option<Arc<str>>> = const { RefCell::new(None) };
}

struct ToolUseScope(Option<Arc<str>>);

impl Drop for ToolUseScope {
    fn drop(&mut self) {
        TOOL_USE_ID.replace(self.0.take());
    }
}

pub fn active_tool_use_id() -> Option<String> {
    TOOL_USE_ID.with_borrow(|id| id.as_deref().map(str::to_owned))
}

pub async fn with_tool_use_id<T>(id: &str, future: impl Future<Output = T>) -> T {
    let id = Arc::from(id);
    let mut future = pin!(future);
    poll_fn(|cx| {
        let _scope = ToolUseScope(TOOL_USE_ID.replace(Some(Arc::clone(&id))));
        future.as_mut().poll(cx)
    })
    .await
}
