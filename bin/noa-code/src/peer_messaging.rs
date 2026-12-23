use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use noa_code_core::file_lock::FileLock;
use noa_code_tools::PermissionRules;
use noa_code_tools::hooks::PeerSocket;
use serde_json::{Value, json};

use crate::{managed_sessions, settings};

mod delivery;
mod held;
mod idle_watch;
mod inbox;
mod message_text;
mod payload;
mod peers;
mod policy;
mod socket;
#[cfg(test)]
mod tests;
mod tools;
mod waiting;

pub(crate) use held::AttachedReviews;
pub(crate) use idle_watch::PeerNotice;
use idle_watch::{CompletedTurn, IdleWatch};
use inbox::queued;
use message_text::peer_preview;
pub(crate) use message_text::{
    conversation_preview, delivery_failure_notice, message, message_notice,
};
pub(crate) use peers::Mentions;
use peers::local_machine_id;
pub(crate) use policy::DeliveryReview;
use policy::{DeliveryPolicy, bypass};
use socket::Socket;
pub(crate) use tools::{List, Send};
pub(crate) use waiting::{WaitingMessage, waiting_in_background};

const RECORD: &str = "peer.json";
const INBOX: &str = "inbox.json";
const INBOX_LOCK: &str = "inbox.lock";
const IDLE_WATCH_OUTCOMES: &str = "idle_watch_outcomes";
const REFUSED_IDLE_WATCHES: &str = "refused_idle_watches";
const ATTACHED_INBOX: &str = "peer-inbox.json";
const LEASE: &str = "lease";
const PAYLOAD_FILES: &str = "payload_files";
const DELIVERY_FAILURES: &str = "delivery_failures";
const MAX_MESSAGE_CHARS: usize = 1_048_576;
const MAX_FRAME_BYTES: usize = 6 * MAX_MESSAGE_CHARS + 1;
const EMPTY_MESSAGE_FRAME: &str = r#"{"type":"user","message":{"role":"user","content":""}}"#;
pub(crate) const MAX_ACCEPTED: usize = 50;
pub(crate) const MESSAGE_PREFIX: &str = "<cross-session-message sender=\"";
pub(crate) const DELIVERY_FAILURE_PREFIX: &str = "<peer-delivery-failure>";
pub(crate) const ATTACHED_REVIEW: &str = "noa_review_peer_message";
const MAX_HELD: usize = 100;
const MAX_RECENT_MESSAGES_PER_SENDER: usize = 30;
const RECENT_MESSAGE_WINDOW_MS: u64 = 5_000;
const MAX_PENDING: usize = 50;
const WATCH_LIFETIME: u64 = 12 * 60 * 60;
const SYSTEM_TEMPORARY_DIRECTORY: &str = "/tmp";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Inbound {
    Accept,
    Hold,
    Refuse,
}

impl Inbound {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "accept" => Some(Self::Accept),
            "hold" => Some(Self::Hold),
            "refuse" => Some(Self::Refuse),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Hold => "hold",
            Self::Refuse => "refuse",
        }
    }

    fn decision(explicit: Option<Self>, receiving_bypass: bool, sender_bypass: bool) -> Self {
        explicit.unwrap_or(if receiving_bypass == sender_bypass {
            Self::Accept
        } else {
            Self::Hold
        })
    }
}

struct Record {
    name: String,
    cwd: PathBuf,
    policy: DeliveryPolicy,
    exiting: bool,
}

pub(crate) struct Session {
    root: PathBuf,
    path: PathBuf,
    id: String,
    rules: Arc<PermissionRules>,
    plan_bypasses: bool,
    config: settings::ConfigFiles,
    review: DeliveryReview,
    record: Mutex<Record>,
    socket: OnceLock<io::Result<Socket>>,
    watches: Mutex<BTreeMap<String, IdleWatch>>,
    completed_turn: Mutex<Option<CompletedTurn>>,
    _lease: FileLock,
}

impl Drop for Session {
    fn drop(&mut self) {
        let retire_inbox = self
            .close_registration()
            .and_then(|policy| self.settle_idle_watches(policy, unix_seconds()))
            .is_ok();
        if let Ok(watches) = self.watches.lock() {
            for (id, watch) in watches.iter() {
                self.forget_watch(id, watch);
            }
        }
        if let Some(socket) = self.socket.take() {
            drop(socket);
        }
        if retire_inbox {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

impl Session {
    pub(crate) fn start(
        config_dir: Option<&Path>,
        cwd: &Path,
        name: Option<&str>,
        rules: Arc<PermissionRules>,
        plan_bypasses: bool,
        config: settings::ConfigFiles,
        review: DeliveryReview,
    ) -> io::Result<Arc<Self>> {
        let mut hash = DefaultHasher::new();
        config_dir
            .map(|path| path.canonicalize().unwrap_or_else(|_| path.to_owned()))
            .hash(&mut hash);
        let root =
            managed_sessions::state_directory()?.join(format!("peers-{:016x}", hash.finish()));
        Self::start_at(&root, cwd, name, rules, plan_bypasses, config, review)
    }

    fn start_at(
        root: &Path,
        cwd: &Path,
        name: Option<&str>,
        rules: Arc<PermissionRules>,
        plan_bypasses: bool,
        config: settings::ConfigFiles,
        review: DeliveryReview,
    ) -> io::Result<Arc<Self>> {
        DirBuilder::new().mode(0o700).recursive(true).create(root)?;
        let root = settings::private_directory(root)?
            .ok_or_else(|| io::Error::other("Peer registry must be private"))?;
        let id = managed_sessions::random_session_id()?;
        let path = root.join(&id);
        DirBuilder::new().mode(0o700).create(&path)?;
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.join(LEASE))?;
        let lease = FileLock::try_exclusive(lease)?;
        let record = Record {
            name: name
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("session-{}", &id[..8])),
            cwd: cwd.to_owned(),
            policy: DeliveryPolicy {
                bypass: bypass(&rules, plan_bypasses),
                inbound: config.cross_session_inbound().0,
            },
            exiting: false,
        };
        let session = Arc::new(Self {
            root,
            path,
            id,
            rules,
            plan_bypasses,
            config,
            review,
            record: Mutex::new(record),
            socket: OnceLock::new(),
            watches: Mutex::default(),
            completed_turn: Mutex::default(),
            _lease: lease,
        });
        session.socket.get_or_init(|| Socket::bind(&session));
        session.publish(&session.record.lock().expect("peer registration"))?;
        Ok(session)
    }

    pub(crate) fn socket_contact(&self) -> Option<Arc<PeerSocket>> {
        self.socket
            .get()?
            .as_ref()
            .ok()
            .map(|socket| socket.contact.clone())
    }

    pub(crate) fn socket_status(&self) -> String {
        match self.socket.get().expect("peer socket initialized") {
            Ok(socket) => format!("uds:{}", socket.contact.path().to_string_lossy()),
            Err(error) => format!("unavailable ({error})"),
        }
    }

    pub(crate) fn socket_error(&self) -> Option<&io::Error> {
        self.socket
            .get()
            .expect("peer socket initialized")
            .as_ref()
            .err()
    }

    pub(crate) fn rename(&self, name: &str) {
        let mut record = self.record.lock().expect("peer registration");
        record.name = name.to_owned();
        let _ = self.publish(&record);
    }

    fn publish(&self, record: &Record) -> io::Result<()> {
        let value = json!({
            "name": record.name, "cwd": record.cwd.to_string_lossy(), "bypass": record.policy.bypass,
            "inbound": record.policy.inbound.map(Inbound::label),
            "exiting": record.exiting,
            "machine": local_machine_id(),
            "socket": self.socket_contact().as_deref().and_then(|contact| contact.path().to_str()),
            (PAYLOAD_FILES): true,
        });
        settings::replace_object(
            &self.path.join(RECORD),
            value.as_object().expect("peer record"),
        )
    }

    fn current_policy(&self) -> DeliveryPolicy {
        DeliveryPolicy {
            bypass: bypass(&self.rules, self.plan_bypasses),
            inbound: self.config.cross_session_inbound().0,
        }
    }

    fn refresh_policy(&self) -> DeliveryPolicy {
        let mut record = self.record.lock().expect("peer registration");
        let policy = self.current_policy();
        if record.policy != policy {
            record.policy = policy;
            let _ = self.publish(&record);
        }
        policy
    }

    fn close_registration(&self) -> io::Result<DeliveryPolicy> {
        let mut record = self.record.lock().expect("peer registration");
        record.policy = self.current_policy();
        record.exiting = true;
        self.publish(&record)?;
        Ok(record.policy)
    }

    fn review_duration(&self, inbound: Option<Inbound>) -> Option<Duration> {
        if self.review.expires && matches!(inbound, None | Some(Inbound::Accept)) {
            self.config.dialog_deadline()
        } else {
            None
        }
    }
}

pub(crate) async fn wait_for_events(session: Option<&Session>) {
    if let Some(session) = session {
        while !session.pending() {
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    } else {
        std::future::pending().await
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn unix_millis() -> u64 {
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}
