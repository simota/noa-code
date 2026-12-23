use crate::support::replies::reply;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

pub(crate) struct FakeAnthropic {
    pub(crate) base: String,
    pub(crate) requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeAnthropic {
    pub(crate) fn answering(answers: &[&str]) -> Self {
        Self::serving(answers.iter().map(|text| reply(text, "end_turn")).collect())
    }

    pub(crate) fn serving(answers: Vec<String>) -> Self {
        Self::serving_with(answers, || {})
    }

    pub(crate) fn serving_with(
        answers: Vec<String>,
        after_reply: impl FnMut() + Send + 'static,
    ) -> Self {
        let count = answers.len();
        let mut answers = answers.into_iter();
        Self::serving_requests(count, move |_| answers.next().unwrap(), after_reply)
    }

    pub(crate) fn serving_requests(
        count: usize,
        mut answer: impl FnMut(&Value) -> String + Send + 'static,
        mut after_reply: impl FnMut() + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for _ in 0..count {
                let (mut socket, _) = listener.accept().unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let body = loop {
                    let n = socket.read(&mut chunk).unwrap();
                    assert!(n > 0, "client closed before sending a full request");
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map_or(0, |value| value.trim().parse().unwrap());
                    if length == 0 {
                        break Value::Null;
                    }
                    if buf.len() >= end + 4 + length {
                        break serde_json::from_slice::<Value>(&buf[end + 4..end + 4 + length])
                            .unwrap();
                    }
                };
                let answer = answer(&body);
                seen.lock().unwrap().push(body);
                let _ = socket.write_all(answer.as_bytes());
                after_reply();
            }
        });
        Self { base, requests }
    }

    pub(crate) fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}
