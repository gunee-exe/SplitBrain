//! Which server a data directory belongs to.
//!
//! Two facts have to be the same at every boot, but are not in the log. A server that starts
//! with another's log votes twice. And the founding voters are what the log's first entries were
//! committed by, so they cannot change afterwards, unlike `--peers`, which grows with the
//! cluster. Both are therefore taken from the command line once and from this file ever after.
use crate::disk::FileDisk;
use sb_raft::{Membership, NodeId};
use sb_storage::Disk;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};

const FILE: &str = "identity";
const HEADER: &str = "splitbrain 1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub id: NodeId,
    /// Empty for a server that joined a running cluster.
    pub founding: Membership,
}

impl Identity {
    /// Makes the directory ours if it is new. Otherwise returns what was recorded then, or fails
    /// if it belongs to another server.
    pub fn claim(self, disk: &FileDisk) -> io::Result<Identity> {
        let path = disk.dir().join(FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if disk.list()?.iter().any(|name| name.starts_with("wal-")) {
                    return Err(refuse("the directory has a log but no identity file"));
                }
                self.record(disk)?;
                return Ok(self);
            }
            Err(e) => return Err(e),
        };
        let recorded = Identity::parse(&text)
            .ok_or_else(|| refuse(&format!("{} is damaged", path.display())))?;
        if recorded.id != self.id {
            return Err(refuse(&format!(
                "{} belongs to server {}, not {}",
                disk.dir().display(),
                recorded.id,
                self.id
            )));
        }
        Ok(recorded)
    }

    /// Durable before the log exists, and there completely or not at all.
    fn record(&self, disk: &FileDisk) -> io::Result<()> {
        let temporary = disk.dir().join("identity.tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(self.to_text().as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, disk.dir().join(FILE))?;
        File::open(disk.dir())?.sync_all()
    }

    fn to_text(&self) -> String {
        let voters: String = self
            .founding
            .voters
            .iter()
            .map(|v| format!(" {v}"))
            .collect();
        format!("{HEADER}\nid {}\nfounding{voters}\n", self.id)
    }

    fn parse(text: &str) -> Option<Identity> {
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let id = lines.next()?.strip_prefix("id ")?.parse().ok()?;
        let voters = lines.next()?.strip_prefix("founding")?;
        let voters = voters
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        lines.next().is_none().then_some(Identity {
            id,
            founding: Membership { voters },
        })
    }
}

fn refuse(why: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, why)
}
