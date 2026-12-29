//! Command lines.
use sb_raft::{Bug, BugSet, Membership, NodeId};
use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::PathBuf;
use std::str::FromStr;

/// Where servers are to be found.
pub type Addresses = BTreeMap<NodeId, String>;

/// A command line split into `--name value`, `--switch` and everything else.
pub struct Flags {
    values: BTreeMap<String, String>,
    positional: Vec<String>,
}

impl Flags {
    /// `--` ends the flags, so that keys and values may start with dashes.
    pub fn parse(
        words: impl IntoIterator<Item = String>,
        with_value: &[&str],
        switches: &[&str],
    ) -> Result<Flags, String> {
        let mut flags = Flags {
            values: BTreeMap::new(),
            positional: Vec::new(),
        };
        let mut words = words.into_iter();
        while let Some(word) = words.next() {
            if word == "--" {
                flags.positional.extend(words);
                break;
            }
            let value = if with_value.contains(&word.as_str()) {
                words.next().ok_or(format!("{word} needs a value"))?
            } else if switches.contains(&word.as_str()) {
                String::new()
            } else if word.starts_with("--") {
                return Err(format!("unknown flag {word}"));
            } else {
                flags.positional.push(word);
                continue;
            };
            if flags.values.insert(word.clone(), value).is_some() {
                return Err(format!("{word} is given twice"));
            }
        }
        Ok(flags)
    }

    pub fn has(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    pub fn get<T: FromStr<Err: Display>>(&self, name: &str) -> Result<Option<T>, String> {
        self.values
            .get(name)
            .map(|text| text.parse().map_err(|e| format!("{name} {text}: {e}")))
            .transpose()
    }

    pub fn require<T: FromStr<Err: Display>>(&self, name: &str) -> Result<T, String> {
        self.get(name)?.ok_or(format!("{name} is missing"))
    }

    pub fn positional(&self) -> &[String] {
        &self.positional
    }
}

/// Parses `1=host:port,2=host:port`.
pub fn parse_addresses(text: &str) -> Result<Addresses, String> {
    let mut addresses = Addresses::new();
    for item in text.split(',') {
        let (id, address) = parse_address(item).ok_or(format!("{item} is not ID=HOST:PORT"))?;
        if addresses.insert(id, address).is_some() {
            return Err(format!("server {id} is listed twice"));
        }
    }
    Ok(addresses)
}

fn parse_address(item: &str) -> Option<(NodeId, String)> {
    let (id, address) = item.split_once('=')?;
    let id = id.parse().ok().filter(|id| *id != 0)?;
    let (host, port) = address.rsplit_once(':')?;
    port.parse::<u16>().ok()?;
    (!host.is_empty()).then(|| (id, address.to_owned()))
}

pub const SERVER_USAGE: &str = "\
usage: sb-server --id N --peers 1=HOST:PORT,2=HOST:PORT,... --data DIR [options]

  --id N               this server's number, unique in the cluster and never reused
  --peers LIST         addresses of all servers; on the very first start of a cluster also its
                       members, so all founding servers must be given the same list
  --data DIR           where the log lives; belongs to one server
  --listen ADDR        default 127.0.0.1:7000. THERE IS NO AUTHENTICATION AND NO ENCRYPTION:
                       whoever can reach this address owns the data
  --advertise ADDR     where other servers reach this one (default: its entry in --peers, else
                       the address it listens on)
  --join               start as a member of nothing, to be added with `sb-client add`
  --snapshot-every N   compact the log after N entries (default 10000, 0 = never)";

#[derive(Clone, Debug)]
pub struct ServerArgs {
    pub id: NodeId,
    pub listen: String,
    pub advertise: Option<String>,
    pub peers: Addresses,
    pub data: PathBuf,
    pub join: bool,
    pub snapshot_every: u64,
    pub bugs: BugSet,
}

impl ServerArgs {
    pub fn parse(words: impl IntoIterator<Item = String>) -> Result<ServerArgs, String> {
        // Not in the usage text: a deliberately broken server is for testing the tests.
        const BUG: &str = "--bug";
        let flags = Flags::parse(
            words,
            &[
                "--id",
                "--listen",
                "--advertise",
                "--peers",
                "--data",
                "--snapshot-every",
                BUG,
            ],
            &["--join"],
        )?;
        if let Some(stray) = flags.positional().first() {
            return Err(format!("unexpected argument {stray}"));
        }

        let id = flags.require("--id")?;
        let peers = parse_addresses(&flags.require::<String>("--peers")?)?;
        let join = flags.has("--join");
        if !join && !peers.contains_key(&id) {
            return Err(format!(
                "server {id} is not in --peers; to add it to a running cluster use --join"
            ));
        }
        Ok(ServerArgs {
            id,
            listen: flags
                .get("--listen")?
                .unwrap_or_else(|| "127.0.0.1:7000".to_owned()),
            advertise: flags
                .get("--advertise")?
                .or_else(|| peers.get(&id).cloned()),
            peers,
            data: flags.require("--data")?,
            join,
            snapshot_every: flags.get("--snapshot-every")?.unwrap_or(10_000),
            bugs: parse_bugs(flags.get::<String>(BUG)?.as_deref())?,
        })
    }

    /// The members of the cluster this server helps to found; none if it joins one.
    pub fn founding(&self) -> Membership {
        let ids = self.peers.keys().copied();
        Membership {
            voters: ids.filter(|_| !self.join).collect(),
        }
    }
}

fn parse_bugs(names: Option<&str>) -> Result<BugSet, String> {
    names
        .into_iter()
        .flat_map(|names| names.split(','))
        .map(|name| Bug::from_name(name).ok_or(format!("unknown bug {name}")))
        .collect()
}
