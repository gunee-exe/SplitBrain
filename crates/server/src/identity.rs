//! Which server a data directory belongs to.
//!
//! Two facts have to be the same at every boot, but are not in the log. A server that starts
//! with another's log votes twice. And the founding voters are what the log's first entries were
//! committed by, so they cannot change afterwards, unlike `--peers`, which grows with the
//! cluster. Both are therefore taken from the command line once and from this file ever after.
//!
//! The file also remembers that there has been a log. Without its log a server has forgotten its
//! votes and what it acknowledged, and must not go on as if it were new. If the whole directory is
//! gone, so is this file, and nothing here can help: see "replacing" in the README.
use crate::disk::FileDisk;
use sb_raft::{Membership, NodeId};
use sb_storage::Disk;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};

const FILE: &str = "identity";
const HEADER: &str = "splitbrain 1";
/// The last line, once there is a log.
const LOG_EXISTS: &str = "log exists";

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
                if has_log(disk)? {
                    return Err(refuse("the directory has a log but no identity file"));
                }
                self.record(disk, false)?;
                return Ok(self);
            }
            Err(e) => return Err(e),
        };
        let (recorded, had_log) = Identity::parse(&text)
            .ok_or_else(|| refuse(&format!("{} is damaged", path.display())))?;
        if recorded.id != self.id {
            return Err(refuse(&format!(
                "{} belongs to server {}, not {}",
                disk.dir().display(),
                recorded.id,
                self.id
            )));
        }
        if had_log && !has_log(disk)? {
            return Err(refuse(&format!(
                "the log in {} is gone, and with it the votes of server {}: remove that server from \
                 the cluster and add one with a new number and an empty directory",
                disk.dir().display(),
                self.id
            )));
        }
        Ok(recorded)
    }

    /// To be called when the log has been created, before anything is promised to anyone.
    pub fn log_exists(&self, disk: &FileDisk) -> io::Result<()> {
        let text = fs::read_to_string(disk.dir().join(FILE))?;
        if text == self.to_text(true) {
            return Ok(());
        }
        self.record(disk, true)
    }

    /// Durable when this returns, and there completely or not at all.
    fn record(&self, disk: &FileDisk, had_log: bool) -> io::Result<()> {
        let temporary = disk.dir().join("identity.tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(self.to_text(had_log).as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, disk.dir().join(FILE))?;
        File::open(disk.dir())?.sync_all()
    }

    fn to_text(&self, had_log: bool) -> String {
        let voters: String = self
            .founding
            .voters
            .iter()
            .map(|v| format!(" {v}"))
            .collect();
        let log = if had_log { LOG_EXISTS } else { "" };
        format!("{HEADER}\nid {}\nfounding{voters}\n{log}", self.id)
    }

    /// Also returns whether there has been a log.
    fn parse(text: &str) -> Option<(Identity, bool)> {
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
        let had_log = match lines.next() {
            None => false,
            Some(LOG_EXISTS) => true,
            Some(_) => return None,
        };
        let founding = Membership { voters };
        lines
            .next()
            .is_none()
            .then_some((Identity { id, founding }, had_log))
    }
}

fn has_log(disk: &FileDisk) -> io::Result<bool> {
    Ok(disk.list()?.iter().any(|name| name.starts_with("wal-")))
}

fn refuse(why: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, why)
}
