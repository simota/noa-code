use std::cell::RefCell;
use std::future::{Future, poll_fn};
use std::path::{Path, PathBuf};
use std::sync::Arc;

thread_local! {
    static DIRECTORY: RefCell<Option<Arc<Path>>> = const { RefCell::new(None) };
}

struct Scope(Option<Arc<Path>>);

impl Drop for Scope {
    fn drop(&mut self) {
        DIRECTORY.replace(self.0.take());
    }
}

pub fn directory() -> Option<Arc<Path>> {
    DIRECTORY.with_borrow(Clone::clone)
}

pub fn for_transcript(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .expect("session transcript filename")
        .to_os_string();
    name.push(".tool-results");
    path.with_file_name(name)
}

pub async fn scope<T>(directory: Option<Arc<Path>>, work: impl Future<Output = T>) -> T {
    let mut work = std::pin::pin!(work);
    poll_fn(|cx| {
        let _scope = Scope(DIRECTORY.replace(directory.clone()));
        work.as_mut().poll(cx)
    })
    .await
}
