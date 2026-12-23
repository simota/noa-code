use std::io::{self, BufRead, IsTerminal, Read};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use reqwest::Url;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const WAIT: Duration = Duration::from_secs(300);
const MAX_REQUEST: u64 = 8192;

pub(super) struct Redirect {
    url: Url,
    uri: String,
    listener: Option<TcpListener>,
}

impl Redirect {
    pub(super) async fn new(fixed: Option<u16>, no_browser: bool) -> Result<Self, String> {
        let manual = no_browser || !browser_available();
        let (port, listener) = match (manual, fixed) {
            (true, Some(port)) => (port, None),
            (manual, port) => match TcpListener::bind(("127.0.0.1", port.unwrap_or(0))).await {
                Ok(listener) => {
                    let port = listener
                        .local_addr()
                        .map_err(|error| error.to_string())?
                        .port();
                    (port, (!manual).then_some(listener))
                }
                Err(_) if manual => {
                    let mut value = [0; 2];
                    std::fs::File::open("/dev/urandom")
                        .and_then(|mut file| file.read_exact(&mut value))
                        .map_err(|error| error.to_string())?;
                    (49152 + (u16::from_ne_bytes(value) & 0x3fff), None)
                }
                Err(error) => {
                    return Err(format!("Cannot listen for MCP OAuth on localhost: {error}"));
                }
            },
        };
        let uri = format!("http://localhost:{port}/callback");
        let url = Url::parse(&uri).expect("loopback redirect");
        Ok(Self { url, uri, listener })
    }

    pub(super) fn uri(&self) -> &str {
        &self.uri
    }

    pub(super) async fn authorize(
        self,
        authorization: &Url,
        state: &str,
        issuer: &Url,
    ) -> Result<String, String> {
        let terminal = io::stdin().is_terminal();
        let response = async {
            eprintln!("Open this URL to sign in to the MCP server:\n{authorization}");
            if let Some(listener) = self.listener {
                crate::mcp::elicitation::open_url(authorization.as_str());
                let received = receive(listener, &self.url, state, issuer);
                if terminal {
                    tokio::select! {
                        result = received => result,
                        line = terminal_paste() => Ok(callback(line?.trim(), &self.url, state, issuer)?),
                    }
                } else {
                    received.await
                }
            } else {
                let line = if terminal {
                    terminal_paste().await?
                } else {
                    eprintln!("Paste the full redirect URL after signing in:");
                    pipe_paste().await?
                };
                Ok(callback(line.trim(), &self.url, state, issuer)?)
            }
        };
        let response = tokio::time::timeout(WAIT, response);
        let callback = if terminal {
            crate::tui::with_async_dialog(response).await
        } else {
            response.await
        }
        .map_err(|_| "MCP OAuth callback timed out")??;
        match callback {
            Callback::Code(code) => Ok(code),
            Callback::Denied => Err("MCP OAuth authorization was denied".into()),
        }
    }
}

fn browser_available() -> bool {
    cfg!(target_os = "macos")
        || std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
}

enum Callback {
    Code(String),
    Denied,
}

fn callback(
    input: &str,
    redirect: &Url,
    expected_state: &str,
    issuer: &Url,
) -> Result<Callback, &'static str> {
    let url = Url::parse(input).map_err(|_| "Invalid MCP OAuth callback URL")?;
    let mut target = url.clone();
    target.set_query(None);
    if &target != redirect {
        return Err("MCP OAuth callback does not match the configured redirect");
    }
    let mut state = None;
    let mut code = None;
    let mut error = None;
    let mut received_issuer = None;
    for (key, value) in url.query_pairs() {
        let target = match key.as_ref() {
            "state" => &mut state,
            "code" => &mut code,
            "error" => &mut error,
            "iss" => &mut received_issuer,
            _ => continue,
        };
        if target.replace(value.into_owned()).is_some() {
            return Err("MCP OAuth callback contains a duplicate parameter");
        }
    }
    if state.as_deref() != Some(expected_state) {
        return Err("MCP OAuth callback state does not match this sign-in");
    }
    if let Some(value) = received_issuer
        && Url::parse(&value).as_ref().ok() != Some(issuer)
    {
        return Err("MCP OAuth callback has an unexpected issuer");
    }
    match (code, error) {
        (Some(code), None) if !code.is_empty() => Ok(Callback::Code(code)),
        (None, Some(_)) => Ok(Callback::Denied),
        _ => Err("MCP OAuth callback does not contain an authorization result"),
    }
}

async fn receive(
    listener: TcpListener,
    redirect: &Url,
    state: &str,
    issuer: &Url,
) -> Result<Callback, String> {
    loop {
        let (mut stream, _) = listener.accept().await.map_err(|error| error.to_string())?;
        let checked =
            tokio::time::timeout(Duration::from_secs(3), read_request(&mut stream, redirect)).await;
        let result = match checked {
            Ok(Ok(path)) => callback(&path, redirect, state, issuer),
            _ => Err("Invalid MCP OAuth callback request"),
        };
        let (status, text) = if result.is_ok() {
            (
                "200 OK",
                "The sign-in response was received. Return to noa-code.",
            )
        } else {
            (
                "400 Bad Request",
                "This callback does not match an active noa-code sign-in.",
            )
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len(),
        );
        let _ =
            tokio::time::timeout(Duration::from_secs(2), stream.write_all(reply.as_bytes())).await;
        if let Ok(result) = result {
            return Ok(result);
        }
    }
}

async fn read_request(stream: &mut TcpStream, redirect: &Url) -> io::Result<String> {
    let mut reader = BufReader::new(stream.take(MAX_REQUEST));
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let mut parts = line.split_ascii_whitespace();
    if parts.next() != Some("GET") {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = parts
        .next()
        .filter(|path| path.starts_with("/callback?"))
        .ok_or(io::ErrorKind::InvalidData)?
        .to_owned();
    let port = redirect
        .port_or_known_default()
        .expect("OAuth callback port");
    let host = format!("localhost:{port}");
    let mut valid_host = false;
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("Host")
        {
            if valid_host
                || !(value.trim().eq_ignore_ascii_case(&host)
                    || port == 80 && value.trim().eq_ignore_ascii_case("localhost"))
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            valid_host = true;
        }
    }
    if !valid_host {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(format!("http://{host}{path}"))
}

async fn pipe_paste() -> Result<String, String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("mcp-oauth-stdin".into())
        .spawn(move || {
            let mut line = String::new();
            let line = io::stdin()
                .lock()
                .take(MAX_REQUEST + 1)
                .read_line(&mut line)
                .map(|_| line);
            let _ = send.send(line);
        })
        .map_err(|error| error.to_string())?;
    let line = receive
        .await
        .map_err(|_| "Could not read the MCP OAuth callback")?
        .map_err(|error| error.to_string())?;
    if line.is_empty() || line.len() as u64 > MAX_REQUEST {
        return Err("Expected a full MCP OAuth redirect URL".into());
    }
    Ok(line)
}

pub(super) fn prompt_client_password() -> Result<String, String> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err("Set MCP_CLIENT_SECRET or use an interactive terminal to enter the MCP OAuth client secret".into());
    }
    let password = read_hidden("MCP OAuth client secret: ").map_err(|error| error.to_string());
    eprintln!();
    password
}

#[derive(Default)]
struct HiddenInput {
    line: String,
}

impl HiddenInput {
    fn new(prompt: &str) -> io::Result<Self> {
        eprint!("{prompt}");
        std::io::Write::flush(&mut io::stderr())?;
        Ok(Self::default())
    }

    fn accept(&mut self, event: Event) -> io::Result<Option<String>> {
        match event {
            Event::Paste(paste) => self.line.push_str(&paste),
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter => return Ok(Some(std::mem::take(&mut self.line))),
                KeyCode::Esc => return Err(io::ErrorKind::Interrupted.into()),
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                KeyCode::Backspace => {
                    self.line.pop();
                }
                KeyCode::Char(letter)
                    if !letter.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.line.push(letter);
                }
                _ => {}
            },
            _ => {}
        }
        if self.line.len() as u64 > MAX_REQUEST {
            return Err(io::Error::other("MCP OAuth input is too large"));
        }
        Ok(None)
    }
}

async fn terminal_paste() -> Result<String, String> {
    let _mode = crate::tui::InputMode::enter_mode(io::stderr().is_terminal().then_some(true))
        .map_err(|error| error.to_string())?;
    let mut input =
        HiddenInput::new("Paste the full redirect URL after signing in (Esc cancels):\r\n")
            .map_err(|error| error.to_string())?;
    while let Some(event) = crate::tui::read_dialog_event(None)
        .await
        .map_err(|error| error.to_string())?
    {
        match input.accept(event) {
            Ok(Some(line)) => return Ok(line),
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("MCP OAuth sign-in canceled".into())
}

pub(crate) fn read_hidden(prompt: &str) -> io::Result<String> {
    let _mode = crate::tui::InputMode::enter_mode(Some(true))?;
    let mut input = HiddenInput::new(prompt)?;
    let until = Instant::now() + WAIT;
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if crossterm::event::poll(remaining)?
            && let Some(line) = input.accept(crossterm::event::read()?)?
        {
            return Ok(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_oauth_hidden_input_accepts_paste_and_supports_canceling() {
        let mut input = HiddenInput::default();
        assert_eq!(
            input
                .accept(Event::Paste("https://localhost/callback?code=abcx".into()))
                .unwrap(),
            None
        );
        assert_eq!(
            input.accept(Event::Key(KeyCode::Backspace.into())).unwrap(),
            None
        );
        assert_eq!(
            input
                .accept(Event::Key(KeyCode::Enter.into()))
                .unwrap()
                .as_deref(),
            Some("https://localhost/callback?code=abc")
        );
        assert_eq!(
            input
                .accept(Event::Key(KeyCode::Esc.into()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn mcp_oauth_callback_checks_redirect_state_and_issuer() {
        let redirect = Url::parse("http://localhost:32178/callback").unwrap();
        let issuer = Url::parse("https://auth.example/tenant").unwrap();
        let valid = "http://localhost:32178/callback?code=123&state=expected&iss=https%3A%2F%2Fauth.example%2Ftenant";
        assert!(
            matches!(callback(valid, &redirect, "expected", &issuer), Ok(Callback::Code(code)) if code == "123")
        );
        for invalid in [
            valid.replace("32178", "32179"),
            valid.replace("expected", "wrong"),
            valid.replace("tenant", "other"),
            format!("{valid}&state=expected"),
            format!("{valid}#fragment"),
        ] {
            assert!(callback(&invalid, &redirect, "expected", &issuer).is_err());
        }
    }
}
