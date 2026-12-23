use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;

use noa_code_core::ModelError;

pub const CLIENT_CERT: &str = "CLAUDE_CODE_CLIENT_CERT";
pub const CLIENT_KEY: &str = "CLAUDE_CODE_CLIENT_KEY";
pub const CLIENT_KEY_PASSPHRASE: &str = "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE";
pub const DISABLE_RELOAD: &str = "CLAUDE_CODE_DISABLE_MTLS_RELOAD_ON_STALE_CONNECTION";
const ENCRYPTED_BEGIN: &str = "-----BEGIN ENCRYPTED PRIVATE KEY-----";
const ENCRYPTED_END: &str = "-----END ENCRYPTED PRIVATE KEY-----";

#[derive(Clone, PartialEq, Eq)]
pub struct Passphrase(String);

impl fmt::Debug for Passphrase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Passphrase(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientCertificate {
    pub cert: PathBuf,
    pub key: PathBuf,
    pub passphrase: Option<Passphrase>,
    pub reload_on_stale_connection: bool,
}

impl ClientCertificate {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let path = |name| {
            lookup(name)
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
        };
        let cert = path(CLIENT_CERT)?;
        Some(Self {
            key: path(CLIENT_KEY).unwrap_or_else(|| cert.clone()),
            cert,
            passphrase: lookup(CLIENT_KEY_PASSPHRASE)
                .filter(|value| !value.is_empty())
                .map(Passphrase),
            reload_on_stale_connection: !lookup(DISABLE_RELOAD)
                .as_deref()
                .and_then(noa_code_core::env::switch)
                .unwrap_or(false),
        })
    }

    fn identity(&self) -> Result<reqwest::Identity, ModelError> {
        let read = |path: &PathBuf, name: &str| {
            std::fs::read(path).map_err(|error| {
                ModelError::Protocol(format!(
                    "cannot read the mTLS file {name} ({}): {error}",
                    path.display()
                ))
            })
        };
        let mut pem = read(&self.cert, CLIENT_CERT)?;
        if self.key != self.cert {
            pem.push(b'\n');
            pem.extend(read(&self.key, CLIENT_KEY)?);
        }
        let pem = self.decrypted(pem)?;
        reqwest::Identity::from_pem(&pem).map_err(|error| {
            ModelError::Protocol(format!(
                "cannot load the mTLS client certificate from {CLIENT_CERT} and {CLIENT_KEY}: {error}"
            ))
        })
    }
}

impl ClientCertificate {
    fn decrypted(&self, pem: Vec<u8>) -> Result<Vec<u8>, ModelError> {
        let text = String::from_utf8_lossy(&pem);
        let Some(start) = text.find(ENCRYPTED_BEGIN) else {
            if text.contains("ENCRYPTED") {
                return Err(ModelError::Protocol(format!(
                    "the mTLS key in {CLIENT_KEY} uses legacy PEM encryption, which noa-code cannot decrypt. Convert it to an encrypted PKCS#8 key with `openssl pkcs8 -topk8`"
                )));
            }
            return Ok(pem);
        };
        let Some(passphrase) = &self.passphrase else {
            return Err(ModelError::Protocol(format!(
                "the mTLS key in {CLIENT_KEY} is encrypted; set {CLIENT_KEY_PASSPHRASE} to its passphrase"
            )));
        };
        let unreadable = |detail: String| {
            ModelError::Protocol(format!(
                "cannot decrypt the mTLS key in {CLIENT_KEY} with {CLIENT_KEY_PASSPHRASE}: {detail}"
            ))
        };
        let end = text[start..]
            .find(ENCRYPTED_END)
            .map(|end| start + end + ENCRYPTED_END.len())
            .ok_or_else(|| unreadable("the PEM block has no end line".into()))?;
        let (_, document) = pkcs8::Document::from_pem(&text[start..end])
            .map_err(|error| unreadable(error.to_string()))?;
        let key = pkcs8::EncryptedPrivateKeyInfo::try_from(document.as_bytes())
            .and_then(|info| info.decrypt(passphrase.0.as_bytes()))
            .map_err(|error| unreadable(error.to_string()))?
            .to_pem("PRIVATE KEY", pkcs8::LineEnding::LF)
            .map_err(|error| unreadable(error.to_string()))?;
        Ok(format!("{}{}{}", &text[..start], key.as_str(), &text[end..]).into_bytes())
    }
}

#[derive(Clone)]
pub(crate) struct Clients {
    pub(crate) plain: reqwest::Client,
    pub(crate) scoped: reqwest::Client,
}

pub(crate) struct MtlsClients {
    certificate: ClientCertificate,
    loaded: Mutex<Option<Clients>>,
}

impl MtlsClients {
    pub(crate) fn new(certificate: ClientCertificate) -> Self {
        Self {
            certificate,
            loaded: Mutex::new(None),
        }
    }

    pub(crate) fn certificate(&self) -> &ClientCertificate {
        &self.certificate
    }

    pub(crate) fn clients(
        &self,
        plain: impl FnOnce() -> reqwest::ClientBuilder,
        scoped: impl FnOnce() -> reqwest::ClientBuilder,
    ) -> Result<Clients, ModelError> {
        let mut loaded = self.loaded.lock().expect("mTLS clients");
        if let Some(clients) = loaded.as_ref() {
            return Ok(clients.clone());
        }
        let identity = self.certificate.identity()?;
        let build = |builder: reqwest::ClientBuilder| {
            builder.identity(identity.clone()).build().map_err(|error| {
                ModelError::Protocol(format!("cannot use the mTLS client certificate: {error}"))
            })
        };
        let clients = Clients {
            plain: build(plain())?,
            scoped: build(scoped())?,
        };
        *loaded = Some(clients.clone());
        Ok(clients)
    }

    pub(crate) fn connection_failed(&self) {
        if self.certificate.reload_on_stale_connection {
            *self.loaded.lock().expect("mTLS clients") = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Directory(PathBuf);

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn generated_identity(name: &str) -> (Directory, PathBuf, PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("noa-code-mtls-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let cert = directory.join("client-cert");
        let key = directory.join("client-key");
        let status = std::process::Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
            .arg("ec_paramgen_curve:prime256v1")
            .args([
                "-nodes",
                "-days",
                "2",
                "-subj",
                "/CN=noa-code-fixture",
                "-keyout",
            ])
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stderr(std::process::Stdio::null())
            .status()
            .expect("openssl generates the fixture certificate");
        assert!(status.success());
        (Directory(directory), cert, key)
    }

    fn lookup(pairs: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn the_certificate_needs_a_path_and_reload_is_on_by_default() {
        assert_eq!(ClientCertificate::from_lookup(lookup(vec![])), None);
        let certificate =
            ClientCertificate::from_lookup(lookup(vec![(CLIENT_CERT, "/fixture/both".into())]))
                .unwrap();
        assert_eq!(certificate.key, PathBuf::from("/fixture/both"));
        assert!(certificate.reload_on_stale_connection);
        let fixed = ClientCertificate::from_lookup(lookup(vec![
            (CLIENT_CERT, "/fixture/cert".into()),
            (CLIENT_KEY, "/fixture/key".into()),
            (DISABLE_RELOAD, "1".into()),
        ]))
        .unwrap();
        assert_eq!(fixed.key, PathBuf::from("/fixture/key"));
        assert!(!fixed.reload_on_stale_connection);
    }

    #[test]
    fn a_connection_error_rereads_the_files_unless_reload_is_disabled() {
        let (_directory, cert, key) = generated_identity("reload");
        for (reload, rereads) in [("0", true), ("1", false)] {
            std::fs::copy(&cert, cert.with_extension("good")).unwrap();
            let certificate = ClientCertificate::from_lookup(lookup(vec![
                (CLIENT_CERT, cert.display().to_string()),
                (CLIENT_KEY, key.display().to_string()),
                (DISABLE_RELOAD, reload.into()),
            ]))
            .unwrap();
            let clients = MtlsClients::new(certificate);
            clients
                .clients(reqwest::Client::builder, reqwest::Client::builder)
                .unwrap();
            std::fs::write(&cert, "not a certificate").unwrap();
            assert!(
                clients
                    .clients(reqwest::Client::builder, reqwest::Client::builder)
                    .is_ok()
            );
            clients.connection_failed();
            assert_eq!(
                clients
                    .clients(reqwest::Client::builder, reqwest::Client::builder)
                    .is_err(),
                rereads
            );
            std::fs::rename(cert.with_extension("good"), &cert).unwrap();
        }
    }

    #[test]
    fn missing_and_encrypted_keys_are_reported_by_variable() {
        let missing = ClientCertificate::from_lookup(lookup(vec![(
            CLIENT_CERT,
            "/nonexistent/noa-code-cert".into(),
        )]))
        .unwrap();
        let error = MtlsClients::new(missing)
            .clients(reqwest::Client::builder, reqwest::Client::builder)
            .err()
            .unwrap();
        assert!(error.to_string().contains(CLIENT_CERT), "{error}");
        let (_directory, cert, key) = generated_identity("encrypted");
        std::fs::write(
            &key,
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n",
        )
        .unwrap();
        let encrypted = ClientCertificate::from_lookup(lookup(vec![
            (CLIENT_CERT, cert.display().to_string()),
            (CLIENT_KEY, key.display().to_string()),
            (CLIENT_KEY_PASSPHRASE, "fixture".into()),
        ]))
        .unwrap();
        let error = MtlsClients::new(encrypted)
            .clients(reqwest::Client::builder, reqwest::Client::builder)
            .err()
            .unwrap();
        assert!(error.to_string().contains(CLIENT_KEY_PASSPHRASE), "{error}");
    }

    #[test]
    fn an_encrypted_pkcs8_key_loads_with_its_passphrase() {
        let (_directory, cert, key) = generated_identity("passphrase");
        let encrypted = key.with_extension("encrypted");
        let status = std::process::Command::new("openssl")
            .args(["pkcs8", "-topk8", "-v2", "aes-256-cbc", "-in"])
            .arg(&key)
            .arg("-out")
            .arg(&encrypted)
            .args(["-passout", "pass:fixture-passphrase"])
            .status()
            .expect("openssl encrypts the fixture key");
        assert!(status.success());
        let load = |passphrase: Option<&str>| {
            let mut pairs = vec![
                (CLIENT_CERT, cert.display().to_string()),
                (CLIENT_KEY, encrypted.display().to_string()),
            ];
            pairs.extend(passphrase.map(|value| (CLIENT_KEY_PASSPHRASE, value.to_owned())));
            let certificate = ClientCertificate::from_lookup(lookup(pairs)).unwrap();
            assert!(!format!("{certificate:?}").contains("fixture-passphrase"));
            MtlsClients::new(certificate)
                .clients(reqwest::Client::builder, reqwest::Client::builder)
                .map(|_| ())
        };
        load(Some("fixture-passphrase")).unwrap();
        for passphrase in [None, Some("wrong-passphrase")] {
            let error = load(passphrase).unwrap_err();
            assert!(error.to_string().contains(CLIENT_KEY_PASSPHRASE), "{error}");
        }
    }

    #[test]
    fn a_legacy_encrypted_pem_key_is_refused_with_a_conversion_hint() {
        let (_directory, cert, key) = generated_identity("legacy");
        std::fs::write(
            &key,
            "-----BEGIN EC PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-256-CBC,00\n\nAAAA\n-----END EC PRIVATE KEY-----\n",
        )
        .unwrap();
        let certificate = ClientCertificate::from_lookup(lookup(vec![
            (CLIENT_CERT, cert.display().to_string()),
            (CLIENT_KEY, key.display().to_string()),
            (CLIENT_KEY_PASSPHRASE, "fixture".into()),
        ]))
        .unwrap();
        let error = MtlsClients::new(certificate)
            .clients(reqwest::Client::builder, reqwest::Client::builder)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("openssl pkcs8 -topk8"),
            "{error}"
        );
    }
}
