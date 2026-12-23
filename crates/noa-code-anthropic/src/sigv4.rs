use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::{digest, hmac};
use noa_code_core::ModelError;
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::aws_credentials::AwsCredentials;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const UNSIGNED_HEADERS: [&str; 7] = [
    "authorization",
    "connection",
    "expect",
    "host",
    "transfer-encoding",
    "user-agent",
    "x-amzn-trace-id",
];

pub(crate) struct Scope<'a> {
    pub(crate) region: &'a str,
    pub(crate) service: &'a str,
}

pub(crate) fn sign_request(
    request: &mut reqwest::Request,
    credentials: &AwsCredentials,
    scope: &Scope<'_>,
    time: SystemTime,
) -> Result<(), ModelError> {
    let body = match request.body() {
        None => &[][..],
        Some(body) => body.as_bytes().ok_or_else(|| {
            ModelError::Protocol("cannot sign a streaming request body for AWS".into())
        })?,
    };
    let added = signature_headers(
        request.method().as_str(),
        request.url(),
        request.headers(),
        body,
        credentials,
        scope,
        time,
    )?;
    for (name, value) in added {
        request.headers_mut().insert(name, value);
    }
    Ok(())
}

fn signature_headers(
    method: &str,
    url: &Url,
    headers: &HeaderMap,
    body: &[u8],
    credentials: &AwsCredentials,
    scope: &Scope<'_>,
    time: SystemTime,
) -> Result<Vec<(HeaderName, HeaderValue)>, ModelError> {
    let (date, timestamp) = amz_date(time);
    let mut added = vec![("x-amz-date", timestamp.clone())];
    if let Some(token) = &credentials.session_token {
        added.push(("x-amz-security-token", token.clone()));
    }
    let mut canonical: BTreeMap<String, Vec<String>> = BTreeMap::new();
    canonical.insert("host".into(), vec![host(url)]);
    for (name, value) in headers {
        if UNSIGNED_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let value = value.to_str().map_err(|_| {
            ModelError::Protocol(format!("cannot sign the non-ASCII {name} header for AWS"))
        })?;
        canonical
            .entry(name.as_str().to_owned())
            .or_default()
            .push(value.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    for (name, value) in &added {
        canonical.insert((*name).to_owned(), vec![value.clone()]);
    }
    let signed_headers = canonical.keys().cloned().collect::<Vec<_>>().join(";");
    let canonical_headers: String = canonical
        .iter()
        .map(|(name, values)| format!("{name}:{}\n", values.join(",")))
        .collect();
    let canonical_request = format!(
        "{method}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{}",
        canonical_uri(url),
        canonical_query(url),
        sha256_hex(body)
    );
    let credential_scope = format!("{date}/{}/{}/aws4_request", scope.region, scope.service);
    let string_to_sign = format!(
        "{ALGORITHM}\n{timestamp}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signing_key = [scope.region, scope.service, "aws4_request"].iter().fold(
        hmac_sha256(
            format!("AWS4{}", credentials.secret_access_key).as_bytes(),
            date.as_bytes(),
        ),
        |key, part| hmac_sha256(&key, part.as_bytes()),
    );
    let signature = hex(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));
    let authorization = format!(
        "{ALGORITHM} Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key_id
    );
    added.push(("authorization", authorization));
    added
        .into_iter()
        .map(|(name, value)| {
            let mut value = HeaderValue::from_str(&value).map_err(|_| {
                ModelError::Protocol(
                    "AWS credentials contain characters a header cannot carry".into(),
                )
            })?;
            value.set_sensitive(name != "x-amz-date");
            Ok((HeaderName::from_static(name), value))
        })
        .collect()
}

fn host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

fn canonical_uri(url: &Url) -> String {
    match url.path() {
        "" => "/".into(),
        path => uri_encode(path, true),
    }
}

fn canonical_query(url: &Url) -> String {
    let mut pairs: Vec<_> = url
        .query_pairs()
        .map(|(key, value)| (uri_encode(&key, false), uri_encode(&value, false)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn uri_encode(text: &str, keep_slash: bool) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || keep_slash && byte == b'/'
        {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn amz_date(time: SystemTime) -> (String, String) {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let second_of_day = seconds % 86_400;
    let date = format!("{year:04}{month:02}{day:02}");
    let timestamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        second_of_day / 3_600,
        second_of_day / 60 % 60,
        second_of_day % 60
    );
    (date, timestamp)
}

pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = i64::from(month);
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

pub(crate) fn sha1_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, data).as_ref())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
        .as_ref()
        .to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const ACCESS_KEY_ID: &str = "AKIDEXAMPLE";
    const SECRET_ACCESS_KEY: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const SUITE_TIME: u64 = 1_440_938_160;

    fn credentials(session_token: Option<&str>) -> AwsCredentials {
        AwsCredentials {
            access_key_id: ACCESS_KEY_ID.into(),
            secret_access_key: SECRET_ACCESS_KEY.into(),
            session_token: session_token.map(str::to_owned),
            expiration: None,
        }
    }

    fn authorization(
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        session_token: Option<&str>,
    ) -> Vec<(String, String)> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        signature_headers(
            method,
            &Url::parse(url).unwrap(),
            &map,
            b"",
            &credentials(session_token),
            &Scope {
                region: "us-east-1",
                service: "service",
            },
            UNIX_EPOCH + Duration::from_secs(SUITE_TIME),
        )
        .unwrap()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect()
    }

    fn signature(headers: &[(String, String)]) -> &str {
        let authorization = &headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .unwrap()
            .1;
        authorization.rsplit_once("Signature=").unwrap().1
    }

    #[test]
    fn signs_the_aws_sigv4_suite_get_vanilla_request() {
        let headers = authorization("GET", "https://example.amazonaws.com/", &[], None);
        assert_eq!(
            headers,
            [
                ("x-amz-date".to_owned(), "20150830T123600Z".to_owned()),
                (
                    "authorization".to_owned(),
                    "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn signs_the_aws_sigv4_suite_post_vanilla_request() {
        let headers = authorization("POST", "https://example.amazonaws.com/", &[], None);
        assert_eq!(
            signature(&headers),
            "5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b"
        );
    }

    #[test]
    fn signs_the_aws_sigv4_suite_query_order_request() {
        let headers = authorization(
            "GET",
            "https://example.amazonaws.com/?Param2=value2&Param1=value1",
            &[],
            None,
        );
        assert_eq!(
            signature(&headers),
            "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
        );
    }

    #[test]
    fn signs_the_aws_sigv4_suite_header_value_trim_request() {
        let headers = authorization(
            "GET",
            "https://example.amazonaws.com/",
            &[("my-header1", " value1"), ("my-header2", "\"a   b   c\"")],
            None,
        );
        let authorization = &headers[1].1;
        assert!(authorization.contains("SignedHeaders=host;my-header1;my-header2;x-amz-date,"));
        assert_eq!(
            signature(&headers),
            "acc3ed3afb60bb290fc8d2dd0098b9911fcaa05412b367055dee359757a9c736"
        );
    }

    #[test]
    fn signs_the_aws_sigv4_suite_session_token_request() {
        let token = "6e86291e8372ff2a2260956d9b8aae1d763fbf315fa00fa31553b73ebf194267";
        let headers = authorization("GET", "https://example.amazonaws.com/", &[], Some(token));
        assert_eq!(
            headers[1],
            ("x-amz-security-token".to_owned(), token.to_owned())
        );
        assert!(
            headers[2]
                .1
                .contains("SignedHeaders=host;x-amz-date;x-amz-security-token,")
        );
        assert_eq!(
            signature(&headers),
            "07ec1639c89043aa0e3e2de82b96708f198cceab042d4a97044c66dd9f74e7f8"
        );
    }

    #[test]
    fn bedrock_model_paths_are_encoded_twice_and_the_body_is_hashed() {
        let url = Url::parse(
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/arn:aws:bedrock:us-east-1:0:application-inference-profile%2Fx/invoke",
        )
        .unwrap();
        assert_eq!(
            canonical_uri(&url),
            "/model/arn%3Aaws%3Abedrock%3Aus-east-1%3A0%3Aapplication-inference-profile%252Fx/invoke"
        );
        let mut request = reqwest::Client::new()
            .post(url)
            .header("content-type", "application/json")
            .header("user-agent", "unsigned")
            .body("{}")
            .build()
            .unwrap();
        sign_request(
            &mut request,
            &credentials(None),
            &Scope {
                region: "us-east-1",
                service: "bedrock",
            },
            UNIX_EPOCH + Duration::from_secs(SUITE_TIME),
        )
        .unwrap();
        let authorization = request.headers()["authorization"].to_str().unwrap();
        assert!(authorization.contains(
            "/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date,"
        ));
        assert!(request.headers()["authorization"].is_sensitive());
        assert_eq!(
            sha256_hex(b"{}"),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
    }

    #[test]
    fn calendar_conversion_round_trips_leap_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(
            days_from_civil(2015, 8, 30) * 86_400 + 45_360,
            SUITE_TIME as i64
        );
    }
}
