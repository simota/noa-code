use std::future::Future;
use std::io;

use noa_code_agent::Interrupt;
use tokio::task::JoinSet;

pub(super) async fn until_interrupted<T>(
    interrupt: Option<&Interrupt>,
    work: impl Future<Output = T>,
) -> Option<T> {
    match interrupt {
        Some(interrupt) => interrupt.until(work).await,
        None => Some(work.await),
    }
}

pub(super) async fn join_in_order<T: 'static>(
    mut pending: JoinSet<(usize, io::Result<T>)>,
) -> Vec<io::Result<T>> {
    let mut answers = Vec::new();
    while let Some(result) = pending.join_next().await {
        answers.push(result.unwrap_or_else(|error| (usize::MAX, Err(io::Error::other(error)))));
    }
    answers.sort_by_key(|(index, _)| *index);
    answers.into_iter().map(|(_, output)| output).collect()
}
