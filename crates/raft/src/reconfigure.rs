//! Membership changes, one server at a time (dissertation, section 4.1).
use crate::*;

impl Raft {
    /// Replaces the voters. The new set applies from the moment it is in the log.
    pub fn propose_config(&mut self, voters: Membership) -> Result<Index, ProposeError> {
        self.require_leader()?;
        let one_in_flight = self.log.config_index() > self.commit;
        // Correct: wait for an entry of this term to commit. Majorities overlap only between
        // neighbouring configurations. An earlier leader may have left behind a different change
        // that we have never seen, and two servers apart is far enough for a split. Committing
        // under the old configuration first rules out that the other change ever commits.
        let settled = self.commit >= self.lead.term_start;
        if one_in_flight || !(settled || self.cfg.bugs.has(Bug::EarlyReconfig)) {
            return Err(ProposeError::ConfigInFlight);
        }
        if voters.voters.is_empty() || !voters.is_one_step_from(self.log.membership()) {
            return Err(ProposeError::InvalidConfig);
        }
        let index = self.append_own(Payload::Config(voters));
        self.track_peers();
        Ok(index)
    }
}
