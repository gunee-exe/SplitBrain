//! Clients talking to the cluster.
use super::{Body, Event, Phase, World};
use crate::net::Addr;
use crate::node::Power;
use crate::queue::Micros;
use crate::report::HistoryOp;
use crate::trace::TraceKind;
use sb_raft::NodeId;
use sb_replica::ClientResult;

/// Pause before following a hint, and before trying blindly while there is no leader.
const REDIRECT_BACKOFF: Micros = 1_000;
const BLIND_BACKOFF: Micros = 15_000;

impl World<'_> {
    pub(super) fn on_client_next(&mut self, i: usize) {
        if self.phase != Phase::Turbulent || self.clients[i].is_finished() {
            return;
        }
        let history = &mut self.rec.history;
        let op = self.clients[i].begin(history.len());
        history.push(HistoryOp {
            id: history.len() as u64 + 1,
            client: op.cmd.client,
            op: op.cmd.op.clone(),
            call: self.queue.now(),
            done: None,
            ret: None,
            answered_by: None,
        });
        self.send_request(i);
    }

    /// (Re)sends the operation in flight to the client's current target.
    fn send_request(&mut self, i: usize) {
        let now = self.queue.now();
        let client = &mut self.clients[i];
        let (attempt, timeout) = client.next_attempt();
        let Some(op) = &client.in_flight else { return };
        let (id, to, op_id) = (client.id, client.target, op.history as u64 + 1);
        let cmd = op.cmd.clone();
        self.rec.mix([now, id, op_id, to]);
        self.rec.trace(now, || TraceKind::Invoke {
            op: op_id,
            client: id,
            to,
        });
        self.queue
            .after(timeout, Event::ClientTimeout { client: i, attempt });
        let req = id << 32 | u64::from(attempt);
        self.send(Addr::Client(id), Addr::Node(to), Body::Request { req, cmd });
    }

    pub(super) fn on_client_timeout(&mut self, i: usize, attempt: u32) {
        if self.clients[i].awaits(attempt) {
            self.clients[i].on_timeout();
            self.move_on(i);
            self.send_request(i);
        }
    }

    pub(super) fn on_client_retry(&mut self, i: usize, attempt: u32) {
        if self.clients[i].awaits(attempt) {
            self.send_request(i);
        }
    }

    pub(super) fn on_response(&mut self, node: NodeId, req: u64, result: ClientResult) {
        let i = (req >> 32) as usize - 1;
        let attempt = req as u32;
        match result {
            ClientResult::Ok(reply) => {
                let Some(op) = self.clients[i].on_ok(attempt, &reply) else {
                    return;
                };
                let now = self.queue.now();
                let record = &mut self.rec.history[op.history];
                record.done = Some(now);
                record.ret = Some(reply);
                record.answered_by = Some(node);
                let id = record.id;
                self.rec.mix([now, id]);
                self.rec.trace(now, || TraceKind::Return { op: id });
                self.queue
                    .after(self.clients[i].think_time(), Event::ClientNext(i));
                self.settle_early();
            }
            ClientResult::NotLeader { hint } if self.clients[i].awaits(attempt) => {
                let backoff = match hint.filter(|&h| h != node) {
                    Some(hint) => {
                        self.clients[i].target = hint;
                        REDIRECT_BACKOFF
                    }
                    None => {
                        self.move_on(i);
                        BLIND_BACKOFF
                    }
                };
                self.queue
                    .after(backoff, Event::ClientRetry { client: i, attempt });
            }
            ClientResult::NotLeader { .. } | ClientResult::Busy => {}
        }
    }

    /// Points a client at the next node in the address book, cyclically.
    fn move_on(&mut self, i: usize) {
        let count = self.nodes.len() as NodeId;
        let nodes = &self.nodes;
        self.clients[i].move_on(|id| {
            (id..id + count)
                .map(|n| n % count + 1)
                .find(|&n| !matches!(nodes[n as usize - 1].power, Power::Unborn))
                .expect("clusters start with at least one node")
        });
    }
}
