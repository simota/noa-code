use super::*;

#[test]
fn rate_limits_server_errors_and_broken_connections_are_transient() {
    let http = |status| ModelError::Http {
        status,
        body: String::new(),
        retry_after: None,
    };
    for transient in [
        http(429),
        http(500),
        http(529),
        ModelError::Transport("reset".into()),
        ModelError::Unavailable("overloaded_error".into()),
    ] {
        assert!(transient.is_transient(), "{transient}");
    }
    for permanent in [
        http(400),
        http(401),
        http(404),
        ModelError::Protocol("bad".into()),
        ModelError::ContextOverflow("prompt is too long".into()),
    ] {
        assert!(!permanent.is_transient(), "{permanent}");
    }
}
