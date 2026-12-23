use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

use serde_json::{Map, Value};

use super::{
    ElicitationNotifications, ElicitationRequest, PENDING_SERVER_REQUEST_LIMIT, WorkspaceRoots,
};

pub(super) const MAX_ROUNDS: usize = 10;

pub(super) struct InputRound {
    pub(super) origin: Arc<AtomicBool>,
    state: Option<String>,
    requests: Option<InputRequests>,
}

pub(super) struct InputRequests {
    session: Option<ElicitationNotifications>,
    roots: Option<WorkspaceRoots>,
    entries: Vec<(String, RoundInput)>,
}

enum RoundInput {
    Elicitation(ElicitationRequest),
    Roots,
}

impl InputRound {
    pub(super) fn parse(
        result: &Value,
        origin: Arc<AtomicBool>,
        session: Option<ElicitationNotifications>,
        roots: Option<WorkspaceRoots>,
    ) -> Result<Self, &'static str> {
        let state = match result.get("requestState") {
            Some(Value::String(state)) => Some(state.clone()),
            Some(_) => return Err("MCP requestState must be an opaque string"),
            None => None,
        };
        let requests = match result.get("inputRequests") {
            Some(Value::Object(requests)) => {
                if requests.len() > PENDING_SERVER_REQUEST_LIMIT {
                    return Err("MCP server requested too many inputs in one round");
                }
                Some(InputRequests::parse(requests.iter(), session, roots)?)
            }
            Some(_) => return Err("MCP inputRequests must be an object"),
            None => None,
        };
        if state.is_none() && requests.is_none() {
            return Err("MCP server returned input_required without inputRequests or requestState");
        }
        Ok(Self {
            origin,
            state,
            requests,
        })
    }

    pub(super) async fn respond(self, params: &mut Value) {
        let has_requests = self.requests.is_some();
        let responses = match self.requests {
            Some(requests) => requests.respond().await,
            None => Map::new(),
        };
        if responses.is_empty() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let params = params.as_object_mut().expect("MCP request parameters");
        params.remove("requestState");
        params.remove("inputResponses");
        if let Some(state) = self.state {
            params.insert("requestState".into(), Value::String(state));
        }
        if has_requests {
            params.insert("inputResponses".into(), Value::Object(responses));
        }
    }
}

impl InputRequests {
    pub(super) fn parse<'a>(
        requests: impl Iterator<Item = (&'a String, &'a Value)>,
        session: Option<ElicitationNotifications>,
        roots: Option<WorkspaceRoots>,
    ) -> Result<Self, &'static str> {
        let entries = requests
            .map(|(id, request)| {
                let unsupported = "MCP server requested an unsupported type of input";
                if request.get("id").is_some() {
                    return Err(unsupported);
                }
                let request = match request["method"].as_str() {
                    Some("elicitation/create") if session.is_some() => RoundInput::Elicitation(
                        ElicitationRequest::from_round(id, &request["params"])
                            .ok_or("MCP server returned invalid elicitation parameters")?,
                    ),
                    Some("roots/list") if roots.is_some() => RoundInput::Roots,
                    _ => return Err(unsupported),
                };
                Ok((id.clone(), request))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            session,
            roots,
            entries,
        })
    }

    pub(super) async fn respond(self) -> Map<String, Value> {
        let mut responses = Map::new();
        for (id, request) in self.entries {
            let response = request
                .respond(self.session.as_ref(), self.roots.as_ref(), false)
                .await;
            responses.insert(id, response);
        }
        responses
    }

    pub(super) fn into_task_responses(
        self,
    ) -> impl Iterator<Item = (String, impl Future<Output = Value> + Send)> {
        self.entries.into_iter().map(move |(id, request)| {
            let session = self.session.clone();
            let roots = self.roots.clone();
            let response = async move {
                request
                    .respond(session.as_ref(), roots.as_ref(), true)
                    .await
            };
            (id, response)
        })
    }
}

impl RoundInput {
    async fn respond(
        self,
        session: Option<&ElicitationNotifications>,
        roots: Option<&WorkspaceRoots>,
        task: bool,
    ) -> Value {
        match self {
            Self::Elicitation(request) => {
                let session = session.expect("elicitation handler");
                if task {
                    session.answer_task(request).await
                } else {
                    session.answer_round(request).await
                }
            }
            Self::Roots => roots.expect("MCP workspace roots").list(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{ElicitationHandler, ElicitationResponse};
    use async_trait::async_trait;
    use serde_json::json;

    struct NoDialogs;

    #[async_trait]
    impl ElicitationHandler for NoDialogs {
        async fn request(&self, _: ElicitationRequest) -> ElicitationResponse {
            panic!("malformed input round reached the user")
        }
    }

    #[test]
    fn malformed_and_unadvertised_inputs_are_rejected_before_a_round_starts() {
        let origin = Arc::<AtomicBool>::default();
        let session = ElicitationNotifications::new(Arc::new(NoDialogs));
        let form = json!({"method":"elicitation/create","params":{
            "message":"Choose a project","requestedSchema":{"type":"object"}
        }});
        for result in [
            json!({}),
            json!({"requestState":123}),
            json!({"inputRequests":[form]}),
            json!({"inputRequests":{"valid":form,"roots":{"method":"roots/list"}}}),
            json!({"inputRequests":{"bad_url":{"method":"elicitation/create","params":{
                "mode":"url","message":"Connect","url":"file:///fixture"
            }}}}),
            json!({"inputRequests":{"bad_schema":{"method":"elicitation/create","params":{
                "message":"Choose","requestedSchema":{"type":"object","$ref":"https://fixture.test/schema.json"}
            }}}}),
        ] {
            assert!(
                InputRound::parse(&result, origin.clone(), Some(session.clone()), None).is_err(),
                "{result}"
            );
        }
        let result = json!({"inputRequests":{"valid":form}});
        assert!(InputRound::parse(&result, origin.clone(), None, None).is_err());
        assert!(InputRound::parse(&result, origin, Some(session), None).is_ok());
    }
}
