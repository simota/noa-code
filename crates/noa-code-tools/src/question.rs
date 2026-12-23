use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Map, Value, json};

use crate::{PermissionRules, hooks};

static QUESTION_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type":"object",
        "properties":{
            "questions":{
                "type":"array","minItems":1,"maxItems":4,
                "items":{
                    "type":"object",
                    "properties":{
                        "question":{"type":"string","minLength":1},
                        "header":{"type":"string","minLength":1,"maxLength":12},
                        "multiSelect":{"type":"boolean"},
                        "options":{
                            "type":"array","minItems":2,"maxItems":4,
                            "items":{
                                "type":"object",
                                "properties":{
                                    "label":{"type":"string","minLength":1},
                                    "description":{"type":"string"}
                                },
                                "required":["label","description"],"additionalProperties":false
                            }
                        }
                    },
                    "required":["question","header","options","multiSelect"],"additionalProperties":false
                }
            },
            "metadata":{"type":"object","properties":{"source":{"type":"string"}},"additionalProperties":false}
        },
        "required":["questions"],"additionalProperties":false
    })
});

static QUESTION_VALIDATOR: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::validator_for(&QUESTION_SCHEMA).expect("valid question schema"));

pub struct AskUserQuestion(pub Arc<PermissionRules>);

impl AskUserQuestion {
    pub const NAME: &str = "AskUserQuestion";

    pub fn question_input(mut input: Value) -> Result<Value, &'static str> {
        let fields = input
            .as_object_mut()
            .ok_or("AskUserQuestion requires an object")?;
        for key in ["answers", "annotations", "response", "timedOut"] {
            fields.remove(key);
        }
        if !QUESTION_VALIDATOR.is_valid(&input) {
            return Err(
                "AskUserQuestion requires 1–4 questions with short headers and 2–4 options each",
            );
        }
        let mut names = BTreeSet::new();
        for question in questions(&input) {
            let name = field(question, "question");
            if name.trim().is_empty() || !names.insert(name) {
                return Err("Question text must be nonempty and unique");
            }
        }
        Ok(input)
    }

    pub fn has_answer(input: &Value) -> bool {
        ["answers", "response", "annotations"]
            .iter()
            .any(|key| input.get(key).is_some())
    }

    pub fn accepted_answer(original: &Value, mut input: Value) -> Result<Value, &'static str> {
        if input["questions"] != original["questions"] {
            return Err("Return the original questions with the user's answers");
        }
        let original = Self::question_input(original.clone())?;
        let fields = input
            .as_object_mut()
            .expect("answer with questions is an object");
        let timed_out = match fields.remove("timedOut") {
            None => false,
            Some(Value::Bool(value)) => value,
            _ => return Err("Question timeout status must be a boolean"),
        };
        let response = match fields.remove("response") {
            None => None,
            Some(value) if value.as_str().is_some_and(|text| !text.trim().is_empty()) => {
                Some(value)
            }
            _ => return Err("A free-form response must be nonempty text"),
        };
        let answers = take_map(fields, "answers")?;
        let annotations = take_map(fields, "annotations")?;
        let questions = questions(&original);
        for key in answers.keys().chain(annotations.keys()) {
            if !questions
                .iter()
                .any(|question| field(question, "question") == key)
            {
                return Err("Answer and annotation keys must match the question text");
            }
        }
        let mut normalized = Map::new();
        for question in questions {
            let text = field(question, "question");
            let annotation = annotations.get(text);
            if let Some(annotation) = annotation {
                validate_annotation(annotation)?;
            }
            let answer = match answers.get(text) {
                Some(value) if value.is_string() => value.as_str().unwrap().to_owned(),
                Some(Value::Array(values)) if question["multiSelect"] == true => values
                    .iter()
                    .map(|value| value.as_str().filter(|text| !text.trim().is_empty()))
                    .collect::<Option<Vec<_>>>()
                    .ok_or("Multi-select answers must contain nonempty strings")?
                    .join(", "),
                Some(_) => return Err("Answer each question with text or a multi-select list"),
                None => String::new(),
            };
            if !answer.trim().is_empty() {
                normalized.insert(text.to_owned(), json!(answer));
            } else if let Some(status) = annotation.and_then(|value| value["unanswered"].as_str()) {
                normalized.insert(text.to_owned(), json!(unanswered_description(status)));
            } else if response.is_none() {
                return Err("Return an answer or unanswered annotation for each question");
            }
        }
        let mut result = json!({"questions":original["questions"], "answers":normalized});
        if let Some(response) = response {
            result["response"] = response;
        }
        if !annotations.is_empty() {
            result["annotations"] = Value::Object(annotations);
        }
        if timed_out {
            result["timedOut"] = Value::Bool(true);
        }
        Ok(result)
    }

    pub fn render_answer(value: &Value) -> String {
        if let Some(response) = value["response"].as_str() {
            return format!("The user responded: {response}");
        }
        let mut text = String::from("User answers");
        for question in questions(value) {
            let question = field(question, "question");
            let annotation = &value["annotations"][question];
            let answer = if let Some(status) = annotation["unanswered"].as_str() {
                unanswered_description(status)
            } else {
                value["answers"][question]
                    .as_str()
                    .expect("validated answer")
            };
            text.push_str(&format!("\n- {question} {answer}"));
            if let Some(notes) = annotation["notes"].as_str() {
                text.push_str(&format!("\n  {notes}"));
            }
        }
        if value["timedOut"] == true {
            text.push_str("\nThe question timed out while the user may be away. Use your judgment for unanswered questions. You can ask again later if needed.");
        }
        text
    }
}

fn questions(input: &Value) -> &[Value] {
    input["questions"].as_array().expect("validated questions")
}

fn field<'a>(question: &'a Value, name: &str) -> &'a str {
    question[name].as_str().expect("validated question text")
}

fn take_map(
    fields: &mut Map<String, Value>,
    key: &str,
) -> Result<Map<String, Value>, &'static str> {
    match fields.remove(key) {
        None => Ok(Map::new()),
        Some(Value::Object(values)) => Ok(values),
        _ => Err("Answers and annotations must be objects"),
    }
}

fn validate_annotation(annotation: &Value) -> Result<(), &'static str> {
    if annotation.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| match key.as_str() {
            "preview" | "notes" => value.is_string(),
            "unanswered" => matches!(
                value.as_str(),
                Some("skipped" | "replied_in_chat" | "dismissed" | "timed_out")
            ),
            _ => false,
        })
    }) {
        Ok(())
    } else {
        Err("Invalid question annotation")
    }
}

fn unanswered_description(status: &str) -> &'static str {
    match status {
        "skipped" => "The user skipped this question.",
        "replied_in_chat" => "The user replied in chat instead.",
        "dismissed" => "The user dismissed this question.",
        "timed_out" => "No answer was submitted before the question timed out.",
        _ => unreachable!("validated unanswered status"),
    }
}

#[async_trait]
impl Tool for AskUserQuestion {
    fn available(&self) -> bool {
        self.0.permits_tool(Self::NAME) && !self.0.prompts_disabled()
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: Self::NAME.into(),
            description: "Ask the user one to four clarifying questions with distinct choices."
                .into(),
            input_schema: QUESTION_SCHEMA.clone(),
        }
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        if !self.available() || !hooks::tool_approved(Self::NAME) {
            return ToolOutput::rejected(
                "AskUserQuestion requires an answer from the permission host",
            );
        }
        match Self::accepted_answer(&input, input.clone()) {
            Ok(answer) => ToolOutput::ok(Self::render_answer(&answer)).with_response(answer),
            Err(error) => ToolOutput::rejected(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Value {
        let options = json!([
            {"label":"One","description":"First choice"},
            {"label":"Two","description":"Second choice"}
        ]);
        json!({"questions":[
            {"question":"Which items?","header":"Items","multiSelect":true,"options":options},
            {"question":"Add a note?","header":"Note","multiSelect":false,"options":options}
        ]})
    }

    #[tokio::test]
    async fn answers_are_only_accepted_under_host_approval_and_skips_are_typed() {
        let tool = AskUserQuestion(Arc::default());
        let cwd = ToolContext { cwd: ".".into() };
        let mut answered = input();
        answered["answers"] = json!({"Which items?":["One","Two"]});
        answered["annotations"] = json!({"Add a note?":{"unanswered":"skipped"}});
        let denied = tool.run(answered.clone(), &cwd).await;
        assert!(matches!(
            denied.disposition,
            noa_code_core::ToolDisposition::Rejected
        ));

        let output =
            hooks::with_tool_approval(AskUserQuestion::NAME.into(), tool.run(answered, &cwd)).await;
        assert_eq!(
            output.content,
            "User answers\n- Which items? One, Two\n- Add a note? The user skipped this question."
        );
        let noa_code_core::ToolDisposition::Completed(Some(output)) = output.disposition else {
            panic!("expected a structured question result");
        };
        assert_eq!(output["answers"]["Which items?"], "One, Two");
        assert_eq!(
            output["annotations"]["Add a note?"]["unanswered"],
            "skipped"
        );
    }

    #[test]
    fn question_input_ignores_model_answers_and_requires_matching_host_questions() {
        let mut original = input();
        original["answers"] = json!({"Which items?":"invented by the model"});
        original["response"] = json!("invented");
        original["annotations"] = json!({"Add a note?":{"unanswered":"dismissed"}});
        let request = AskUserQuestion::question_input(original).unwrap();
        assert_eq!(request, input());
        let mut changed = input();
        changed["questions"][0]["question"] = json!("Ask a different question?");
        changed["response"] = json!("Answer to a different question");
        assert_eq!(
            AskUserQuestion::accepted_answer(&request, changed),
            Err("Return the original questions with the user's answers")
        );
        let mut freeform = input();
        freeform["response"] = json!("Use custom items.");
        let answer = AskUserQuestion::accepted_answer(&request, freeform).unwrap();
        assert_eq!(answer["answers"], json!({}));
        assert_eq!(
            AskUserQuestion::render_answer(&answer),
            "The user responded: Use custom items."
        );
    }
}
