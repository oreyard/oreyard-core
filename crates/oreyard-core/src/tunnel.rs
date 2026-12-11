//! Friends join from anywhere: a playit.gg tunnel for each server, run inside Oreyard.
//!
//! playit.gg keeps a public address (like `lr-struggle.tun.ply.gg`) and passes every
//! connection to it down a link that this PC opened itself, so no router setup is needed. The
//! code that holds that link is playit's own open-source agent (BSD-2), used here as a
//! library: no separate program, no background service on the PC.
//!
//! Three parts:
//! - [`Link`]: connects Oreyard to a playit.gg account. The person approves it in their
//!   browser; Oreyard gets a key and keeps it in a private file. It never sees a password.
//! - [`Playit`]: what's saved: the key, and each server's tunnel and address.
//! - [`Tunnels`]: runs the agent on its own thread, makes or updates a tunnel when a server
//!   asks for one, and reports addresses back as [`TunnelEvent`]s.
//!
//! Everything playit-specific stays in this file, so playit can later be swapped for a relay
//! of our own without touching the app.

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use playit_agent_core::{
    agent_control::errors::SetupError,
    network::{
        origin_lookup::OriginLookup, tcp::tcp_settings::TcpSettings, udp::udp_settings::UdpSettings,
    },
    playit_agent::{PlayitAgent, PlayitAgentSettings},
};
use playit_api_client::{
    PlayitApi,
    api::{
        AccountTunnelAllocation, AccountTunnels, AgentRunDataV1, ApiError, ApiErrorNoFail,
        ApiResponseError, AssignedAgentCreate, AuthError, ClaimAgentType, ClaimSetupResponse,
        PortType, ReqClaimExchange, ReqClaimSetup, ReqTunnelsCreate, ReqTunnelsList,
        ReqTunnelsUpdate, TunnelCreateError, TunnelOfflineReason, TunnelOrigin, TunnelOriginCreate,
        TunnelType,
    },
};
use rand::Rng;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::{Error, Result};

/// playit.gg's service.
const API: &str = "https://api.playit.gg";
/// The page where a person approves Oreyard; the code goes on the end.
const CLAIM_PAGE: &str = "https://playit.gg/claim/";
/// The name Oreyard gives itself on playit.gg's approval page.
const AGENT_VERSION: &str = concat!("Oreyard ", env!("CARGO_PKG_VERSION"));

/// How often to ask playit.gg again while something is on its way (a new tunnel's address, a
/// lost connection), and how often once everything is settled.
const BUSY_CHECK: Duration = Duration::from_secs(3);
const QUIET_CHECK: Duration = Duration::from_secs(60);
/// After this long without an address, say so instead of waiting silently.
const ADDRESS_PATIENCE: Duration = Duration::from_secs(60);
/// playit.gg's longest tunnel name, kept well under to be safe.
const NAME_MAX: usize = 32;
/// A tunnel just made can take a while to show anywhere. Until this long has passed, a
/// missing tunnel is "on its way", never "gone": no second one is made.
const NEVER_TWICE_WITHIN: Duration = Duration::from_secs(5 * 60);

/// What Oreyard keeps about playit.gg, in `playit/` inside its data folder.
#[derive(Debug, Clone)]
pub struct Playit {
    dir: PathBuf,
}

/// `playit/tunnels.json`: one tunnel per server, by server name.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    servers: BTreeMap<String, SavedTunnel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedTunnel {
    /// playit.gg's id for the tunnel.
    id: Uuid,
    /// The port on this PC it leads to.
    port: u16,
    /// The public address, once playit.gg has given one.
    address: Option<String>,
    /// The port behind that address. Minecraft finds it by itself; saved since Oreyard 0.1.6.
    #[serde(default)]
    public_port: Option<u16>,
}

impl Playit {
    pub(crate) fn new(root: &Path) -> Playit {
        Playit {
            dir: root.join("playit"),
        }
    }

    /// Is Oreyard connected to a playit.gg account?
    pub fn is_linked(&self) -> bool {
        self.key().is_some()
    }

    /// The address friends use for `server`, if it has one yet.
    pub fn address(&self, server: &str) -> Option<String> {
        self.load()
            .servers
            .remove(server)
            .and_then(|tunnel| tunnel.address)
    }

    /// `server`'s address with the port Minecraft would otherwise look up: for programs that
    /// can't (Oreyard's own check, and some launchers).
    pub fn direct_address(&self, server: &str) -> Option<(String, u16)> {
        let tunnel = self.load().servers.remove(server)?;
        Some((tunnel.address?, tunnel.public_port?))
    }

    /// Every server's address, by server name.
    pub fn addresses(&self) -> BTreeMap<String, String> {
        self.load()
            .servers
            .into_iter()
            .filter_map(|(server, tunnel)| Some((server, tunnel.address?)))
            .collect()
    }

    /// Disconnects from playit.gg: forgets the key and the tunnels. They stay on the playit.gg
    /// account, where they can be deleted; linking again makes new ones.
    pub fn unlink(&self) -> Result<()> {
        for path in [self.key_path(), self.saved_path()] {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(source) => return Err(Error::Write { path, source }),
            }
        }
        Ok(())
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join("agent.key")
    }

    fn saved_path(&self) -> PathBuf {
        self.dir.join("tunnels.json")
    }

    fn key(&self) -> Option<String> {
        let key = fs::read_to_string(self.key_path()).ok()?;
        let key = key.trim();
        (!key.is_empty()).then(|| key.to_string())
    }

    /// Keeps the key where only this user can read it: it lets anyone run tunnels on the
    /// account.
    fn save_key(&self, key: &str) -> Result<()> {
        let path = self.key_path();
        let write = |source| Error::Write {
            path: path.clone(),
            source,
        };
        fs::create_dir_all(&self.dir).map_err(write)?;
        // Made private before the key goes in, so it's never readable by others, even briefly.
        fs::write(&path, "").map_err(write)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(write)?;
        }
        fs::write(&path, key).map_err(write)
    }

    fn load(&self) -> Saved {
        fs::read_to_string(self.saved_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, saved: &Saved) -> Result<()> {
        let path = self.saved_path();
        let write = |source| Error::Write {
            path: path.clone(),
            source,
        };
        fs::create_dir_all(&self.dir).map_err(write)?;
        let text = serde_json::to_string_pretty(saved).expect("tunnels always turn into JSON");
        fs::write(&path, text).map_err(write)
    }
}

/// Connecting Oreyard to a playit.gg account: open [`Link::url`] in the browser, then
/// [`Link::wait`] until the person approves.
#[derive(Debug, Clone)]
pub struct Link {
    code: String,
}

impl Default for Link {
    fn default() -> Link {
        Link::new()
    }
}

impl Link {
    /// A fresh random code. playit.gg ties the approval to it.
    pub fn new() -> Link {
        let mut code = [0u8; 5];
        rand::rng().fill(&mut code);
        Link {
            code: hex::encode(code),
        }
    }

    /// The page to open in the browser.
    pub fn url(&self) -> String {
        format!("{CLAIM_PAGE}{}", self.code)
    }

    /// Waits until the person approves Oreyard on playit.gg, then keeps the key. Blocks, so
    /// call it on its own thread. Setting `cancelled` stops the wait.
    pub fn wait(&self, playit: &Playit, cancelled: &AtomicBool) -> Result<()> {
        let key = runtime()?.block_on(self.claim(cancelled))?;
        playit.save_key(&key)
    }

    async fn claim(&self, cancelled: &AtomicBool) -> Result<String> {
        let api = PlayitApi::create(API.into(), None);
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err(Error::LinkCancelled);
            }
            let setup = api
                .claim_setup(ReqClaimSetup {
                    code: self.code.clone(),
                    agent_type: ClaimAgentType::SelfManaged,
                    version: AGENT_VERSION.into(),
                })
                .await;
            match setup {
                Ok(ClaimSetupResponse::UserAccepted) => break,
                Ok(ClaimSetupResponse::UserRejected) => return Err(Error::LinkRefused),
                // Not approved yet, or the network hiccuped: ask again shortly.
                Ok(_) | Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        }
        // Approved: the key can take a moment to be ready.
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err(Error::LinkCancelled);
            }
            let exchange = api
                .claim_exchange(ReqClaimExchange {
                    code: self.code.clone(),
                })
                .await;
            match exchange {
                Ok(key) => return Ok(key.secret_key),
                Err(ApiError::Fail(_)) | Err(ApiError::ClientError(_)) => {
                    tokio::time::sleep(Duration::from_secs(2)).await
                }
                Err(ApiError::ApiError(error)) => return Err(Error::Playit(describe(&error))),
            }
        }
    }
}

/// What the tunnel service has to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelEvent {
    /// Connected to playit.gg: friends can come in.
    Online,
    /// Not connected (no internet?). It keeps trying by itself.
    Offline,
    /// `server`'s public address, new or changed.
    Address { server: String, address: String },
    /// `server` couldn't get an address, in words.
    Problem { server: String, message: String },
    /// The key no longer works (Oreyard was removed on playit.gg): link again.
    Unlinked,
}

enum Command {
    /// Make sure `server` has a tunnel to `port` on this PC.
    Want { server: String, port: u16 },
}

/// The tunnel service. Runs until dropped.
pub struct Tunnels {
    commands: mpsc::UnboundedSender<Command>,
    stop: Arc<AtomicBool>,
}

impl Tunnels {
    /// Starts the service on its own thread. Every [`TunnelEvent`] goes to `on_event`, called
    /// from that thread.
    pub fn start(playit: Playit, on_event: impl FnMut(TunnelEvent) + Send + 'static) -> Tunnels {
        let (commands, receiver) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            let mut on_event = on_event;
            let Ok(runtime) = runtime() else {
                on_event(TunnelEvent::Offline);
                return;
            };
            runtime.block_on(Service::new(playit, on_event, stopped).run(receiver));
        });
        Tunnels { commands, stop }
    }

    /// Asks for a tunnel for `server`, leading to `port` on this PC. Already there: checks the
    /// port still matches. The address comes back as a [`TunnelEvent::Address`].
    pub fn want(&self, server: &str, port: u16) {
        let _ = self.commands.send(Command::Want {
            server: server.to_string(),
            port,
        });
    }
}

impl Drop for Tunnels {
    fn drop(&mut self) {
        // Ends the service at its next check; closing the channel wakes it straight away.
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A tokio runtime for playit's code, which is written for it. Two worker threads are plenty
/// for a handful of players.
fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| Error::Playit(e.to_string()))
}

/// The running agent: its stop switch and its task.
struct Running {
    cancel: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

struct Service<F> {
    playit: Playit,
    on_event: F,
    stopped: Arc<AtomicBool>,
    api: Option<PlayitApi>,
    key: String,
    lookup: Arc<OriginLookup>,
    agent: Option<Running>,
    online: bool,
    /// Servers asked for, and their ports.
    wanted: BTreeMap<String, u16>,
    /// When each server without an address yet was first asked for.
    waiting_since: BTreeMap<String, Instant>,
    /// Problems already reported, so each is said once.
    told: BTreeMap<String, String>,
    /// When a tunnel was last made for each server.
    made: BTreeMap<String, Instant>,
}

impl<F: FnMut(TunnelEvent)> Service<F> {
    fn new(playit: Playit, on_event: F, stopped: Arc<AtomicBool>) -> Service<F> {
        Service {
            playit,
            on_event,
            stopped,
            api: None,
            key: String::new(),
            lookup: Arc::new(OriginLookup::default()),
            agent: None,
            online: false,
            wanted: BTreeMap::new(),
            waiting_since: BTreeMap::new(),
            told: BTreeMap::new(),
            made: BTreeMap::new(),
        }
    }

    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        let Some(key) = self.playit.key() else {
            (self.on_event)(TunnelEvent::Unlinked);
            return;
        };
        self.api = Some(PlayitApi::create(API.into(), Some(key.clone())));
        self.key = key;
        // The addresses already known, so the app can show them before playit.gg answers.
        for (server, address) in self.playit.addresses() {
            (self.on_event)(TunnelEvent::Address { server, address });
        }

        let mut next = Duration::ZERO;
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(Command::Want { server, port }) => {
                        self.waiting_since.entry(server.clone()).or_insert_with(Instant::now);
                        self.wanted.insert(server, port);
                    }
                    // The app let go of the service.
                    None => break,
                },
                () = tokio::time::sleep(next) => {}
            }
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            next = match self.check().await {
                Ok(busy) if busy => BUSY_CHECK,
                Ok(_) => QUIET_CHECK,
                Err(Unlinked) => {
                    let _ = self.playit.unlink();
                    (self.on_event)(TunnelEvent::Unlinked);
                    break;
                }
            };
        }
        if let Some(agent) = self.agent.take() {
            agent.cancel.cancel();
            let _ = agent.task.await;
        }
    }

    /// One round: keep the agent connected, then each wanted server's tunnel. Returns whether
    /// something is still on its way (check again soon).
    async fn check(&mut self) -> std::result::Result<bool, Unlinked> {
        let api = self.api.clone().expect("set before the first check");
        let data = match api.v1_agents_rundata().await {
            Ok(data) => data,
            Err(ApiErrorNoFail::ApiError(error)) if bad_key(&error) => return Err(Unlinked),
            Err(_) => {
                self.set_online(false);
                return Ok(true);
            }
        };
        // Tells the agent where each tunnel's connections go on this PC.
        self.lookup.update_from_run_data(&data).await;

        if self
            .agent
            .as_ref()
            .is_none_or(|agent| agent.task.is_finished())
        {
            self.agent = None;
            self.set_online(false);
            match self.start_agent().await {
                Ok(running) => {
                    self.agent = Some(running);
                    self.set_online(true);
                }
                Err(error) if bad_setup_key(&error) => return Err(Unlinked),
                // Try again at the next round.
                Err(_) => return Ok(true),
            }
        }

        if self.wanted.is_empty() {
            return Ok(false);
        }
        // Every tunnel of this agent, as the account sees it: a new one shows here at once,
        // well before the agent's own list. Without this list, nothing is made.
        let account = match api
            .tunnels_list(ReqTunnelsList {
                tunnel_id: None,
                agent_id: Some(data.agent_id),
            })
            .await
        {
            Ok(account) => account,
            Err(ApiErrorNoFail::ApiError(error)) if bad_key(&error) => return Err(Unlinked),
            Err(_) => return Ok(true),
        };
        let mut busy = false;
        for (server, port) in self.wanted.clone() {
            busy |= self
                .check_tunnel(&api, &data, &account, &server, port)
                .await;
        }
        Ok(busy)
    }

    async fn start_agent(&self) -> std::result::Result<Running, SetupError> {
        let agent = PlayitAgent::new(
            PlayitAgentSettings {
                api_url: API.into(),
                secret_key: self.key.clone(),
                tcp_settings: TcpSettings::default(),
                udp_settings: UdpSettings::default(),
            },
            self.lookup.clone(),
        )
        .await?;
        let cancel = agent.cancellation_token();
        let task = tokio::spawn(agent.run());
        Ok(Running { cancel, task })
    }

    /// Makes sure `server` has its tunnel; reports the address. Returns whether it's still
    /// on its way.
    ///
    /// Makes a tunnel only when the account has none for this server (by the id kept, or by
    /// its name, in case Oreyard stopped before keeping the id), and never twice in a row.
    async fn check_tunnel(
        &mut self,
        api: &PlayitApi,
        data: &AgentRunDataV1,
        account: &AccountTunnels,
        server: &str,
        port: u16,
    ) -> bool {
        let mut saved = self.playit.load();
        let known = saved.servers.get(server).cloned();
        let name = tunnel_name(server);
        let found = known
            .as_ref()
            .and_then(|known| account.tunnels.iter().find(|tunnel| tunnel.id == known.id))
            .or_else(|| {
                account
                    .tunnels
                    .iter()
                    .find(|tunnel| tunnel.name.as_deref() == Some(name.as_str()))
            });
        let Some(tunnel) = found else {
            if self
                .made
                .get(server)
                .is_some_and(|made| made.elapsed() < NEVER_TWICE_WITHIN)
            {
                return true;
            }
            return self.create(api, data, server, port).await;
        };

        let offline = tunnel.disabled_reason.or(match &tunnel.alloc {
            AccountTunnelAllocation::Disabled(disabled) => Some(disabled.reason),
            _ => None,
        });
        if let Some(reason) = offline {
            self.problem(server, offline_words(reason, tunnel.agent_over_limit));
            return false;
        }
        let leads_to = match &tunnel.origin {
            Some(TunnelOrigin::Agent(agent)) => agent.local_port,
            _ => None,
        };
        if leads_to != Some(port) {
            // The server moved to another port: point the same address at it.
            let _ = api
                .tunnels_update(ReqTunnelsUpdate {
                    tunnel_id: tunnel.id,
                    local_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    local_port: Some(port),
                    agent_id: Some(data.agent_id),
                    enabled: true,
                })
                .await;
            return true;
        }
        // Ready once it has an address and the agent knows the tunnel: only then do
        // connections reach the server.
        let routed = data.tunnels.iter().any(|listed| listed.id == tunnel.id);
        let (address, public_port) = match &tunnel.alloc {
            AccountTunnelAllocation::Allocated(alloc) if routed => {
                (alloc.assigned_domain.clone(), alloc.port_start)
            }
            _ => {
                // playit.gg holds a tunnel back while another one leads to the same port.
                let clash = account.tunnels.iter().any(|other| {
                    other.id != tunnel.id
                        && matches!(&other.origin,
                            Some(TunnelOrigin::Agent(agent)) if agent.local_port == Some(port))
                });
                if clash {
                    self.problem(
                        server,
                        "Another playit.gg address leads to this server's port: delete it on \
                         playit.gg"
                            .into(),
                    );
                } else {
                    self.patience(server, "the address isn't ready yet");
                }
                return true;
            }
        };

        let keep = SavedTunnel {
            id: tunnel.id,
            port,
            address: Some(address.clone()),
            public_port: Some(public_port),
        };
        if known.as_ref() != Some(&keep) {
            saved.servers.insert(server.to_string(), keep);
            let _ = self.playit.save(&saved);
        }
        self.waiting_since.remove(server);
        self.told.remove(server);
        // Said every round: cheap, and the app may have just started listening.
        (self.on_event)(TunnelEvent::Address {
            server: server.to_string(),
            address,
        });
        false
    }

    async fn create(
        &mut self,
        api: &PlayitApi,
        data: &AgentRunDataV1,
        server: &str,
        port: u16,
    ) -> bool {
        let created = api
            .tunnels_create(ReqTunnelsCreate {
                name: Some(tunnel_name(server)),
                tunnel_type: Some(TunnelType::MinecraftJava),
                port_type: PortType::Tcp,
                port_count: 1,
                origin: TunnelOriginCreate::Agent(AssignedAgentCreate {
                    agent_id: data.agent_id,
                    local_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    local_port: Some(port),
                }),
                enabled: true,
                alloc: None,
                firewall_id: None,
                proxy_protocol: None,
            })
            .await;
        match created {
            Ok(id) => {
                self.made.insert(server.to_string(), Instant::now());
                let mut saved = self.playit.load();
                saved.servers.insert(
                    server.to_string(),
                    SavedTunnel {
                        id: id.id,
                        port,
                        address: None,
                        public_port: None,
                    },
                );
                let _ = self.playit.save(&saved);
            }
            // playit.gg only takes tunnels from an agent that has connected once: it will have
            // by the next round.
            Err(ApiError::Fail(TunnelCreateError::AgentVersionTooOld)) => {}
            Err(ApiError::Fail(TunnelCreateError::RequiresVerifiedAccount)) => self.problem(
                server,
                "playit.gg wants you to confirm your email first: look for their email".into(),
            ),
            Err(ApiError::Fail(TunnelCreateError::RequiresPlayitPremium)) => self.problem(
                server,
                "playit.gg's free plan has no room for another server's address".into(),
            ),
            Err(ApiError::Fail(error)) => {
                self.problem(server, format!("playit.gg said no: {error}"))
            }
            Err(ApiError::ApiError(error)) => self.problem(server, describe(&error)),
            // No answer (network): try again.
            Err(ApiError::ClientError(_)) => {}
        }
        true
    }

    /// Reports a wait that's gone on too long, once.
    fn patience(&mut self, server: &str, status: &str) {
        let since = self.waiting_since.get(server).copied();
        if since.is_some_and(|since| since.elapsed() > ADDRESS_PATIENCE) {
            self.problem(
                server,
                format!("playit.gg is still making the address: {status}"),
            );
        }
    }

    fn problem(&mut self, server: &str, message: String) {
        if self.told.get(server) == Some(&message) {
            return;
        }
        self.told.insert(server.to_string(), message.clone());
        (self.on_event)(TunnelEvent::Problem {
            server: server.to_string(),
            message,
        });
    }

    fn set_online(&mut self, online: bool) {
        if self.online != online {
            self.online = online;
            (self.on_event)(if online {
                TunnelEvent::Online
            } else {
                TunnelEvent::Offline
            });
        }
    }
}

/// The key stopped working.
struct Unlinked;

/// Why playit.gg turned an address off, in words.
fn offline_words(reason: TunnelOfflineReason, over_limit: bool) -> String {
    if over_limit {
        return "playit.gg's free plan has no room for another server's address".into();
    }
    match reason {
        TunnelOfflineReason::RequiresPremium | TunnelOfflineReason::OverPortLimit => {
            "playit.gg's free plan has no room for another server's address".into()
        }
        other => format!("playit.gg turned this server's address off ({other:?})"),
    }
}

fn bad_key(error: &ApiResponseError) -> bool {
    matches!(
        error,
        ApiResponseError::Auth(AuthError::InvalidAgentKey | AuthError::NoLongerValid)
    )
}

fn bad_setup_key(error: &SetupError) -> bool {
    matches!(error, SetupError::ApiError(error) if bad_key(error))
}

/// playit.gg's errors in words.
fn describe(error: &ApiResponseError) -> String {
    match error {
        ApiResponseError::Auth(_) => "playit.gg didn't accept Oreyard's key".into(),
        ApiResponseError::Internal(_) => "playit.gg had a problem; try again later".into(),
        other => format!("playit.gg answered: {other:?}"),
    }
}

/// The tunnel's name on playit.gg: "Oreyard " and the server's name, in plain letters (playit
/// takes ASCII only) and not too long.
fn tunnel_name(server: &str) -> String {
    let mut name: String = format!("Oreyard {server}")
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '-'
            }
        })
        .collect();
    name.truncate(NAME_MAX);
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_tunnels_plainly() {
        assert_eq!(tunnel_name("sunny-hills"), "Oreyard sunny-hills");
        assert_eq!(tunnel_name("café"), "Oreyard caf-");
        assert_eq!(tunnel_name(&"a".repeat(50)).len(), NAME_MAX);
    }

    #[test]
    fn links_with_a_fresh_code() {
        let (one, two) = (Link::new(), Link::new());
        assert!(one.url().starts_with("https://playit.gg/claim/"));
        assert_eq!(one.code.len(), 10);
        assert_ne!(one.code, two.code);
    }

    #[test]
    fn keeps_the_key_private_and_the_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let playit = Playit::new(dir.path());
        assert!(!playit.is_linked());

        playit.save_key("secret").unwrap();
        assert!(playit.is_linked());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(playit.key_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let mut saved = Saved::default();
        saved.servers.insert(
            "sunny".into(),
            SavedTunnel {
                id: Uuid::nil(),
                port: 25565,
                address: Some("a.tun.ply.gg".into()),
                public_port: Some(51209),
            },
        );
        saved.servers.insert(
            "new".into(),
            SavedTunnel {
                id: Uuid::nil(),
                port: 25566,
                address: None,
                public_port: None,
            },
        );
        playit.save(&saved).unwrap();
        assert_eq!(playit.address("sunny").as_deref(), Some("a.tun.ply.gg"));
        assert_eq!(playit.address("new"), None);
        assert_eq!(playit.addresses().len(), 1);
        assert_eq!(
            playit.direct_address("sunny"),
            Some(("a.tun.ply.gg".into(), 51209))
        );
        assert_eq!(playit.direct_address("new"), None);

        playit.unlink().unwrap();
        assert!(!playit.is_linked());
        assert!(playit.addresses().is_empty());
        // Twice is fine.
        playit.unlink().unwrap();
    }
}
