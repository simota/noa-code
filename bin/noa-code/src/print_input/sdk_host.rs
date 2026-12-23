use std::future::poll_fn;
use std::io::{self, Write};
use std::task::Poll;

use futures_util::stream::StreamExt;
use noa_code_agent::Interrupt;
use serde_json::Value;
use tokio::sync::mpsc;

use super::{Frame, Stream};
use crate::mcp;
use crate::sdk_hooks::Hooks;
use crate::settings::DirectorySettings;

impl Stream {
    pub(crate) fn configure_mcp(&mut self, mcp: mcp::Connections) {
        self.mcp = mcp;
        self.discover_sdk(self.mcp.sdk_startup());
    }

    pub(crate) fn mcp_host(&self) -> mcp::sdk::Host {
        self.mcp_host.clone()
    }

    pub(crate) fn hooks(&self) -> &Hooks {
        &self.hooks
    }

    pub(crate) fn auto_mode_flag(&self) -> Option<&Value> {
        self.flag_overrides.get("autoMode")
    }

    pub(crate) fn configure_observer_hooks(
        &mut self,
        directories: &DirectorySettings,
        notify_permissions: bool,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        directories.set_observer_callback_input(sender);
        self.observer_input = Some(receiver);
        if notify_permissions {
            self.mcp_wire
                .configure_permission_notifications(directories);
        }
    }

    pub(super) fn queue_observer_callbacks(&mut self, input: Value) {
        if self.initialized {
            self.observer_callbacks
                .extend(self.hooks.observer_callbacks(&self.mcp_host, input));
        }
    }

    pub(super) async fn flush_observer_callbacks(
        &mut self,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        while let Some(input) = self
            .observer_input
            .as_mut()
            .and_then(|input| input.try_recv().ok())
        {
            self.queue_observer_callbacks(input);
        }
        if self.observer_callbacks.is_empty() {
            return Ok(());
        }
        poll_fn(|cx| {
            while let Poll::Ready(Some(())) = self.observer_callbacks.poll_next_unpin(cx) {}
            Poll::Ready(())
        })
        .await;
        self.mcp_wire.flush(writer)
    }

    pub(crate) fn cancel_pending_work(&mut self) {
        self.mcp_wire.close();
        self.observer_callbacks.clear();
        self.observer_input = None;
        self.operations.abort_all();
        self.file_reads.abort_all();
        self.sdk_discovery.abort_all();
    }

    pub(crate) async fn run_exit_hook(
        &mut self,
        input: Value,
        reason: crate::sdk_hooks::EndReason,
        budget: std::time::Duration,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        if self.input_closed || !self.hooks.has_session_end(reason) {
            return Ok(());
        }
        let (host, mut wire) = mcp::sdk::channel();
        let interrupt = Interrupt::default();
        let work = self
            .hooks
            .session_end(host, input, reason, budget, &interrupt);
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                _ = &mut work => return Ok(()),
                Some(outbound) = wire.outbound() => wire.write(writer, outbound)?,
                frame = self.frames.recv() => match frame.transpose()? {
                    Some(Frame::HostResponse { id, response }) => wire.receive(&id, response),
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        }
    }

    pub(super) fn discover_sdk(&mut self, attempts: Vec<mcp::ConnectionAttempt>) {
        for attempt in attempts {
            self.sdk_discovery.spawn(async move {
                let _ = attempt.finish().await;
            });
        }
    }

    pub(super) fn close_input(&mut self) {
        self.input_closed = true;
        self.mcp_wire.close();
        self.observer_callbacks.clear();
        self.observer_input = None;
    }
}

pub(super) async fn next_observer_input(
    input: &mut Option<mpsc::UnboundedReceiver<Value>>,
) -> Option<Value> {
    match input {
        Some(input) => input.recv().await,
        None => None,
    }
}
