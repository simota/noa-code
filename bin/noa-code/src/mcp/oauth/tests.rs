use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, WWW_AUTHENTICATE};
use reqwest::{Client, Method, Url};
use serde_json::{Value, json};

use crate::mcp::oauth::challenge::{challenge, insufficient_scope};
use crate::mcp::oauth::client::{ClientMethod, client_form};
use crate::mcp::oauth::network::Network;
use crate::mcp::oauth::pkce::challenge_for;

#[test]
fn mcp_oauth_client_password_uses_one_advertised_authentication_method() {
    let client = Client::new();
    let url = Url::parse("https://auth.example/token").unwrap();
    let id = "example:client+id";
    let password = "sample password+value";
    let fields = [("grant_type", "authorization_code")];
    let call = |method| {
        let (request, form) = client_form(
            client.post(url.clone()),
            id,
            Some((method, password)),
            &fields,
        )
        .unwrap();
        (request.build().unwrap(), form)
    };
    let (basic, basic_form) = call(ClientMethod::advertised(&Value::Null).unwrap());
    let expected = noa_code_core::encode_base64(b"example%3Aclient%2Bid:sample+password%2Bvalue");
    assert!(basic.headers()[AUTHORIZATION].as_bytes() == format!("Basic {expected}").as_bytes());
    assert!(basic.headers()[AUTHORIZATION].is_sensitive());
    assert_eq!(basic_form, "grant_type=authorization_code");
    let (post, post_form) = call(ClientMethod::advertised(&json!(["client_secret_post"])).unwrap());
    assert!(!post.headers().contains_key(AUTHORIZATION));
    assert!(
        post_form
            == "grant_type=authorization_code&client_id=example%3Aclient%2Bid&client_secret=sample+password%2Bvalue"
    );
    assert!(ClientMethod::advertised(&json!(["none", "private_key_jwt"])).is_err());
}

#[tokio::test]
async fn mcp_oauth_pkce_matches_rfc_7636() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(
        challenge_for(verifier).await.unwrap(),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn mcp_oauth_challenge_selects_bearer_metadata_and_scopes() {
    let mut headers = HeaderMap::new();
    headers.append(WWW_AUTHENTICATE, HeaderValue::from_static(
        "Basic realm=\"one,two\", Bearer resource_metadata=\"https://mcp.example/resource\", scope=\"read tools\"",
    ));
    let challenge = challenge(&headers);
    assert_eq!(
        challenge.metadata.as_deref(),
        Some("https://mcp.example/resource")
    );
    assert_eq!(challenge.scope.as_deref(), Some("read tools"));
}

#[test]
fn mcp_oauth_scope_challenge_keeps_fields_with_their_bearer_scheme() {
    let mut headers = HeaderMap::new();
    headers.append(
        WWW_AUTHENTICATE,
        HeaderValue::from_static(
            "Basic error=insufficient_scope, Bearer scope=earlier, Digest scope=ignored",
        ),
    );
    assert!(insufficient_scope(&headers).is_none());
    headers.append(WWW_AUTHENTICATE, HeaderValue::from_static(
        "Bearer error=insufficient_scope, scope=\"files:read  files:write\", resource_metadata=\"https://example.test/metadata\", Basic scope=ignored",
    ));
    let pending = insufficient_scope(&headers).unwrap();
    assert_eq!(pending.scope.as_deref(), Some("files:read files:write"));
    assert_eq!(
        pending.metadata.as_deref(),
        Some("https://example.test/metadata")
    );
    assert_eq!(challenge(&headers).scope.as_deref(), Some("earlier"));
}

#[test]
fn mcp_oauth_forwards_proxy_headers_only_to_the_resource_origin() {
    let resource = Url::parse("https://mcp.example/mcp").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-proxy-fixture", HeaderValue::from_static("demo"));
    let network = Network::new(&resource, &headers).unwrap();
    let own = network
        .request(
            Method::GET,
            Url::parse("https://mcp.example/metadata").unwrap(),
        )
        .unwrap()
        .build()
        .unwrap();
    let issuer = network
        .request(
            Method::GET,
            Url::parse("https://issuer.example/metadata").unwrap(),
        )
        .unwrap()
        .build()
        .unwrap();
    assert!(own.headers().contains_key("x-proxy-fixture"));
    assert!(!issuer.headers().contains_key("x-proxy-fixture"));
    assert!(
        network
            .request(
                Method::GET,
                Url::parse("https://localhost/metadata").unwrap()
            )
            .is_err()
    );
}
