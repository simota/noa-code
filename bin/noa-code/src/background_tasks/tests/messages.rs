use super::*;
use noa_code_core::{Block, ToolOutput};

#[tokio::test]
async fn fork_followups_arrive_as_user_prompts_and_wait_for_a_closing_run() {
    let mut launch = spec();
    launch.agent_type = "fork".into();
    let tasks = Tasks::default();
    let (finish, wait_for_finish) = tokio::sync::oneshot::channel();
    let id = launch.id.clone();
    assert!(
        !tasks
            .launch(launch, |_| Box::pin(async {
                wait_for_finish.await.unwrap();
                ToolOutput::ok("First run completed.")
            }))
            .is_error
    );
    let job = tasks.running_subagent(&id).unwrap();
    assert!(
        !job.deliver_subagent_prompt("Keep <this> verbatim.")
            .await
            .unwrap()
            .is_error
    );
    assert_eq!(
        job.take_followup(true),
        [Block::Text("Keep <this> verbatim.".into())]
    );
    assert!(job.take_followup(true).is_empty());
    let mut pending = Box::pin(job.deliver_subagent_prompt("Resume afterward."));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(pending.as_mut().poll(cx).is_pending()))
            .await
    );
    finish.send(()).unwrap();
    assert!(pending.await.is_none());
    assert!(tasks.wait_for_report().await);
    assert_eq!(tasks.subagent_tasks()[0].id, id);
    assert_eq!(tasks.subagent_tasks()[0].status, "completed");
    assert!(
        tasks
            .stop_or_dismiss_subagent(&id)
            .starts_with("Dismissed subagent")
    );
    assert!(tasks.subagent_tasks().is_empty());
}

#[tokio::test]
async fn messages_reach_the_named_descendant_in_order_and_finish_before_resume() {
    let tasks = Tasks::default();
    let mut spawn = spec();
    spawn.ancestors = vec!["parent".into()];
    let (close, wait_for_close) = tokio::sync::oneshot::channel();
    let (closing, wait_until_closing) = tokio::sync::oneshot::channel();
    let (finish, wait_for_finish) = tokio::sync::oneshot::channel();
    assert!(
        !tasks
            .launch(spawn, |job| Box::pin(async move {
                wait_for_close.await.unwrap();
                let messages = job.take_messages(true);
                assert_eq!(messages.len(), 2);
                assert!(messages[0].contains("<message>First &lt;step&gt; &amp; more</message>"));
                assert!(messages[1].contains("<message>Second step</message>"));
                assert!(job.take_messages(true).is_empty());
                closing.send(()).unwrap();
                wait_for_finish.await.unwrap();
                ToolOutput::ok("Child's final report.")
            }))
            .is_error
    );
    assert!(tasks.matching("worker", &["sibling".into()]).is_empty());
    assert!(tasks.matching("Inspect a fixture", &[]).is_empty());
    let [job]: [Job; 1] = tasks
        .matching("worker", &["parent".into()])
        .try_into()
        .ok()
        .unwrap();
    assert!(!job.deliver("First <step> & more").await.unwrap().is_error);
    let [same_job]: [Job; 1] = tasks.matching(&job.id, &[]).try_into().ok().unwrap();
    assert!(!same_job.deliver("Second step").await.unwrap().is_error);
    close.send(()).unwrap();
    wait_until_closing.await.unwrap();
    let mut delivery = Box::pin(job.deliver("Message across completion"));
    assert!(
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(delivery.as_mut().poll(cx).is_pending())
        })
        .await
    );
    finish.send(()).unwrap();
    assert!(delivery.await.is_none());
    assert!(job.deliver("Message after completion").await.is_none());
    assert!(
        tasks
            .command(Command::Show(&job.id))
            .contains("Child's final report.")
    );
}
