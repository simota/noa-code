use super::*;

pub(super) struct WorkingPanel {
    pub(super) content: Live,
    pub(super) view: View,
    pub(super) usage: Option<UsagePanel>,
}

impl WorkingPanel {
    pub(super) fn new(content: Live, view: View) -> Self {
        Self {
            content,
            view,
            usage: None,
        }
    }

    pub(super) fn report(title: &'static str, body: &str) -> Self {
        Self::new(Live::report(body), View::report(title))
    }

    pub(super) fn usage(
        command: &str,
        report: crate::usage_view::WorkingUsage,
        account: String,
        api: Option<crate::providers::Api>,
    ) -> Self {
        let title = match command {
            "cost" => "Session cost",
            "stats" => "Local activity",
            _ => "Session usage",
        };
        let usage = UsagePanel {
            session: if command == "stats" {
                String::new()
            } else {
                report.report(command)
            },
            pending_account: api.map(|api| {
                let previous = account.clone();
                Box::pin(async move {
                    crate::usage_view::AccountUsage::refreshed_report(&api, &previous, true).await
                }) as BoxFuture<'static, String>
            }),
            account,
            activity: if command == "cost" {
                String::new()
            } else {
                "Loading local activity…".into()
            },
            pending_activity: (command != "cost")
                .then(|| Box::pin(report.activity()) as BoxFuture<'static, String>),
        };
        Self {
            content: Live::report(&usage.body()),
            view: View::report(title),
            usage: Some(usage),
        }
    }

    pub(super) fn read(&mut self, cx: &mut Context<'_>, redraw: bool) -> io::Result<bool> {
        let updated = self.usage.as_mut().is_some_and(|usage| {
            if !usage.update(cx) {
                return false;
            }
            self.content.update_report(&usage.body());
            true
        });
        self.content.read(&mut self.view, redraw || updated)
    }
}

pub(super) struct UsagePanel {
    pub(super) session: String,
    pub(super) account: String,
    pub(super) activity: String,
    pub(super) pending_account: Option<BoxFuture<'static, String>>,
    pub(super) pending_activity: Option<BoxFuture<'static, String>>,
}

impl UsagePanel {
    pub(super) fn body(&self) -> String {
        [&self.account, &self.session, &self.activity]
            .into_iter()
            .filter(|part| !part.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub(super) fn update(&mut self, cx: &mut Context<'_>) -> bool {
        let mut updated = false;
        for (pending, text) in [
            (&mut self.pending_account, &mut self.account),
            (&mut self.pending_activity, &mut self.activity),
        ] {
            if let Some(future) = pending
                && let Poll::Ready(report) = future.as_mut().poll(cx)
            {
                *pending = None;
                if !report.is_empty() && *text != report {
                    *text = report;
                    updated = true;
                }
            }
        }
        updated
    }
}
