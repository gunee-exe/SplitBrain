use crate::proxy::{Mode, Proxy};
use sb_raft::{NodeId, Role};
use sb_server::args::Addresses;
use sb_server::client::{Client, Timeouts};
use sb_server::protocol::Status;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How long a healthy cluster may take to get anything done. Generous, for busy machines.
const PATIENCE: Duration = Duration::from_secs(20);

/// Servers as child processes. All are killed when this is dropped, also by a panic.
pub struct Cluster {
    dir: PathBuf,
    bug: Option<&'static str>,
    /// Shell command that sets the limits the servers run under.
    limits: &'static str,
    founders: BTreeSet<NodeId>,
    running: BTreeMap<NodeId, Child>,
    /// Where they really listen. Changes with every start.
    backends: BTreeMap<NodeId, SocketAddr>,
    /// What a client connects to. Servers that join also advertise it to the others.
    fronts: BTreeMap<NodeId, Proxy>,
    /// `(from, to)` for connections between founders. As servers talk over the connection they
    /// opened themselves, each direction can be cut by itself.
    links: BTreeMap<(NodeId, NodeId), Proxy>,
}

impl Cluster {
    /// Starts servers `1..=size`.
    pub fn start(size: u64, bug: Option<&'static str>) -> Cluster {
        Cluster::start_limited(size, bug, "")
    }

    pub fn start_limited(size: u64, bug: Option<&'static str>, limits: &'static str) -> Cluster {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("cluster-{}-{n}", std::process::id());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir_all(&dir).unwrap();

        let founders: BTreeSet<NodeId> = (1..=size).collect();
        let pairs = founders
            .iter()
            .flat_map(|&a| founders.iter().map(move |&b| (a, b)))
            .filter(|(a, b)| a != b);
        let mut cluster = Cluster {
            dir,
            bug,
            limits,
            links: pairs.map(|pair| (pair, Proxy::new())).collect(),
            founders,
            running: BTreeMap::new(),
            backends: BTreeMap::new(),
            fronts: BTreeMap::new(),
        };
        for id in cluster.founders.clone() {
            cluster.launch(id);
        }
        cluster
    }

    /// Starts a server for the first time or again. One that is not a founder joins.
    pub fn launch(&mut self, id: NodeId) {
        assert!(!self.running.contains_key(&id), "server {id} is running");
        let front = self.fronts.entry(id).or_insert_with(Proxy::new).address();
        let peers: Vec<String> = self
            .founders
            .iter()
            .map(|&to| {
                let link = self.links.get(&(id, to));
                let address = link.map_or_else(|| self.front(to), Proxy::address);
                format!("{to}={address}")
            })
            .collect();

        // `exec` makes the server take the place of the shell, process id and all.
        let mut command = Command::new("sh");
        command
            .args(["-c", &format!("{}\nexec \"$0\" \"$@\"", self.limits)])
            .arg(env!("CARGO_BIN_EXE_sb-server"))
            .args(["--id", &id.to_string()])
            .args(["--listen", "127.0.0.1:0"])
            .args(["--advertise", &front.to_string()])
            .args(["--peers", &peers.join(",")])
            // Low enough for logs to be compacted and lagging servers to need a snapshot.
            .args(["--snapshot-every", "300"])
            .arg("--data")
            .arg(self.data_dir(id));
        if !self.founders.contains(&id) {
            command.arg("--join");
        }
        if let Some(bug) = self.bug {
            command.args(["--bug", bug]);
        }
        let log = File::options()
            .create(true)
            .append(true)
            .open(self.log_file(id))
            .unwrap();
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .unwrap();

        let stdout = child.stdout.take().unwrap();
        self.running.insert(id, child);
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let address = line
            .trim()
            .strip_prefix("listening on ")
            .unwrap_or_else(|| panic!("server {id} did not start, see {:?}", self.log_file(id)))
            .parse()
            .unwrap();
        self.backends.insert(id, address);
        for proxy in self.proxies_to(id) {
            proxy.set_backend(Some(address));
        }
    }

    /// `kill -9`.
    pub fn kill(&mut self, id: NodeId) {
        let mut child = self.running.remove(&id).expect("running");
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert_eq!(
            status.code(),
            None,
            "server {id} had exited by itself, see {:?}",
            self.log_file(id)
        );
        for proxy in self.proxies_to(id) {
            proxy.set_backend(None);
        }
    }

    pub fn running(&self) -> Vec<NodeId> {
        self.running.keys().copied().collect()
    }

    /// Straight to the server, without a proxy in between.
    pub fn backend(&self, id: NodeId) -> SocketAddr {
        self.backends[&id]
    }

    pub fn pid(&self, id: NodeId) -> u32 {
        self.running[&id].id()
    }

    pub fn data_dir(&self, id: NodeId) -> PathBuf {
        self.dir.join(format!("server-{id}"))
    }

    fn log_file(&self, id: NodeId) -> PathBuf {
        self.dir.join(format!("server-{id}.log"))
    }

    /// Sets the state of the network from one server to another.
    pub fn set_link(&self, from: NodeId, to: NodeId, mode: Mode) {
        // The others know a joined server by its front only. Cutting that cuts off its clients
        // as well, which is a harder test, not an easier one.
        self.links
            .get(&(from, to))
            .unwrap_or(&self.fronts[&to])
            .set_mode(mode);
    }

    pub fn set_front(&self, id: NodeId, mode: Mode) {
        self.fronts[&id].set_mode(mode);
    }

    pub fn open_all_links(&self) {
        for proxy in self.links.values().chain(self.fronts.values()) {
            proxy.set_mode(Mode::Open);
        }
    }

    /// For clients. Stays the same across restarts.
    pub fn addresses(&self) -> Addresses {
        let ids = self.fronts.keys();
        ids.map(|&id| (id, self.front(id).to_string())).collect()
    }

    fn front(&self, id: NodeId) -> SocketAddr {
        self.fronts[&id].address()
    }

    fn proxies_to(&self, id: NodeId) -> impl Iterator<Item = &Proxy> {
        let links = self.links.iter().filter(move |((_, to), _)| *to == id);
        links.map(|(_, proxy)| proxy).chain(self.fronts.get(&id))
    }

    pub fn client(&self) -> Client {
        Client::new(self.addresses(), Timeouts::default())
    }

    /// What the reachable servers say.
    pub fn statuses(&self) -> Vec<Status> {
        let timeouts = Timeouts {
            attempt: Duration::from_millis(200),
            total: Duration::from_millis(200),
        };
        let client = Client::new(self.addresses(), timeouts);
        let running = self.running.keys();
        running.filter_map(|&id| client.status(id).ok()).collect()
    }

    /// The leader of the latest term, going by what the reachable servers say.
    pub fn leader(&self) -> Option<Status> {
        let leaders = self
            .statuses()
            .into_iter()
            .filter(|s| s.role == Role::Leader);
        leaders.max_by_key(|s| s.term)
    }

    pub fn highest_term(&self) -> u64 {
        self.statuses().iter().map(|s| s.term).max().unwrap_or(0)
    }

    pub fn wait_for_leader(&self) -> Status {
        self.wait_for("a leader", Cluster::leader)
    }

    /// Waits until all members have applied the same log.
    pub fn wait_for_convergence(&self) {
        self.wait_for("the members to agree", |cluster| {
            let members = cluster.leader()?.members;
            let statuses = cluster.statuses();
            let applied: BTreeSet<_> = statuses
                .iter()
                .filter(|s| members.contains(&s.id))
                .map(|s| (s.term, s.commit, s.applied, &s.members))
                .collect();
            let present = members.iter().all(|m| statuses.iter().any(|s| s.id == *m));
            (present && applied.len() == 1).then_some(())
        });
    }

    fn wait_for<T>(&self, what: &str, condition: impl Fn(&Cluster) -> Option<T>) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(value) = condition(self) {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "gave up waiting for {what}: {:#?}",
                self.statuses()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        for child in self.running.values_mut() {
            // Fails if it is dead already, which is fine, too.
            let _ = child.kill();
            let _ = child.wait();
        }
        if thread::panicking() {
            eprintln!("the servers' logs and data are in {}", self.dir.display());
        } else {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}
