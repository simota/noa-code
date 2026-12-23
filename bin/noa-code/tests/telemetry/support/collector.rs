use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug)]
pub(crate) struct RecordedRequest {
    pub(crate) path: String,
    pub(crate) headers: BTreeMap<String, String>,
    body: String,
}

impl RecordedRequest {
    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

pub(crate) struct OtlpCollector {
    pub(crate) addr: SocketAddr,
    pub(crate) requests: Arc<Mutex<Vec<RecordedRequest>>>,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) handle: Option<thread::JoinHandle<()>>,
}

impl OtlpCollector {
    pub(crate) fn start() -> Self {
        Self::with_behavior(200, Duration::ZERO)
    }

    pub(crate) fn with_status(status: u16) -> Self {
        Self::with_behavior(status, Duration::ZERO)
    }

    pub(crate) fn with_delay(delay: Duration) -> Self {
        Self::with_behavior(200, delay)
    }

    fn with_behavior(status: u16, delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reqs = requests.clone();
        let stop_flag = stop.clone();
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        if let Some(req) = read_http_request(&mut stream) {
                            reqs.lock().unwrap().push(req);
                        }
                        if !delay.is_zero() {
                            thread::sleep(delay);
                        }
                        let reason = if status == 200 { "OK" } else { "Error" };
                        let reply = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                        );
                        let _ = stream.write_all(reply.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub(crate) fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub(crate) fn metric_datapoints(&self, metric_name: &str) -> Vec<(Vec<Value>, Vec<Value>)> {
        let mut out = Vec::new();
        for req in self.requests() {
            if !req.path.ends_with("/v1/metrics") {
                continue;
            }
            let payload = req.json();
            for rm in payload["resourceMetrics"].as_array().into_iter().flatten() {
                let res_attrs = rm["resource"]["attributes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for sm in rm["scopeMetrics"].as_array().into_iter().flatten() {
                    for metric in sm["metrics"].as_array().into_iter().flatten() {
                        if metric["name"].as_str() == Some(metric_name) {
                            for dp in metric["sum"]["dataPoints"].as_array().into_iter().flatten() {
                                let dp_attrs =
                                    dp["attributes"].as_array().cloned().unwrap_or_default();
                                out.push((res_attrs.clone(), dp_attrs));
                            }
                        }
                    }
                }
            }
        }
        out
    }

    pub(crate) fn log_records(&self, body_name: &str) -> Vec<(Vec<Value>, Value)> {
        let mut out = Vec::new();
        for req in self.requests() {
            if !req.path.ends_with("/v1/logs") {
                continue;
            }
            let payload = req.json();
            for rl in payload["resourceLogs"].as_array().into_iter().flatten() {
                let res_attrs = rl["resource"]["attributes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for sl in rl["scopeLogs"].as_array().into_iter().flatten() {
                    for record in sl["logRecords"].as_array().into_iter().flatten() {
                        if record["body"]["stringValue"].as_str() == Some(body_name) {
                            out.push((res_attrs.clone(), record.clone()));
                        }
                    }
                }
            }
        }
        out
    }

    pub(crate) fn spans(&self, span_name: &str) -> Vec<(Vec<Value>, Value)> {
        let mut out = Vec::new();
        for req in self.requests() {
            if !req.path.ends_with("/v1/traces") {
                continue;
            }
            let payload = req.json();
            for rs in payload["resourceSpans"].as_array().into_iter().flatten() {
                let res_attrs = rs["resource"]["attributes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for ss in rs["scopeSpans"].as_array().into_iter().flatten() {
                    for span in ss["spans"].as_array().into_iter().flatten() {
                        if span["name"].as_str() == Some(span_name) {
                            out.push((res_attrs.clone(), span.clone()));
                        }
                    }
                }
            }
        }
        out
    }
}

impl Drop for OtlpCollector {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn read_http_request(stream: &mut std::net::TcpStream) -> Option<RecordedRequest> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut first_line = String::new();
    if reader.read_line(&mut first_line).ok()? == 0 {
        return None;
    }
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_owned();
    let mut headers = BTreeMap::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    Some(RecordedRequest {
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}
