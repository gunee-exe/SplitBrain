//! Quorum arithmetic.
use crate::{Bug, BugSet, Membership, NodeId};

impl Membership {
    pub fn contains(&self, id: NodeId) -> bool {
        self.voters.contains(&id)
    }

    /// The smallest number of voters such that any two groups of that size overlap.
    pub(crate) fn quorum(&self, bugs: BugSet) -> usize {
        if bugs.has(Bug::QuorumOffByOne) {
            // Correct: strictly more than half. `>= n / 2` lets two disjoint groups decide.
            return (self.voters.len() / 2).max(1);
        }
        self.voters.len() / 2 + 1
    }

    /// Single-server changes are safe because the majorities of the old and the new
    /// configuration always overlap.
    pub(crate) fn is_one_step_from(&self, other: &Membership) -> bool {
        self.voters.symmetric_difference(&other.voters).count() <= 1
    }
}

impl FromIterator<NodeId> for Membership {
    fn from_iter<I: IntoIterator<Item = NodeId>>(voters: I) -> Self {
        Membership {
            voters: voters.into_iter().collect(),
        }
    }
}
