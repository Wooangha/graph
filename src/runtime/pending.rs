use std::collections::{HashMap, HashSet};

use super::types::LogMeta;
use super::{InboxItem, LogKind, NodeState, Party, ReqId, Request, State};

/// Unstarted requests and replies, in inbox order, with reply batches flattened. Status notices
/// are no message anyone waits with, and neither are the user's answers to questions: the log
/// already shows them and there is nothing to edit or cancel (pending-messages spec 1).
pub fn waiting_inbox(node: &NodeState, requests: &HashMap<ReqId, Request>) -> Vec<InboxItem> {
    let flat = node.flat_inbox_with_notices();
    let key = |item: &InboxItem| {
        item.reply_child().filter(|_| !item.is_notice()).map(|child| {
            requests.get(&child).and_then(|req| req.parent).map_or((false, child), |parent| (true, parent))
        })
    };
    let resumed_reply = node.resumed.then(|| flat.first().and_then(key)).flatten();
    let skip = resumed_reply.map_or(0, |parent| flat.iter().take_while(|item| key(item) == Some(parent)).count());
    flat.into_iter()
        .enumerate()
        .filter_map(|(pos, item)| {
            let waiting = match &item {
                _ if item.is_notice() => false,
                _ if item
                    .reply_child()
                    .and_then(|child| requests.get(&child))
                    .is_some_and(Request::is_user_question) =>
                {
                    false
                }
                InboxItem::Request(id) => requests.get(id).is_some_and(|req| {
                    req.open
                        && req.started_ms.is_none()
                        && (!req.started_ms_missing
                            || (req.pending == 0 && node.current.as_ref() != Some(&item) && (pos > 0 || !node.resumed)))
                }),
                _ => pos >= skip,
            };
            waiting.then_some(item)
        })
        .collect()
}

impl State {
    /// Replaces an arrival entry only when other work has passed it, or it leaves without a turn.
    pub(super) fn record_user_request(&mut self, request: ReqId, turn: Option<u64>, force: bool) {
        let Some(req) =
            self.requests.get(&request).filter(|req| req.from == Party::User && req.started_ms.is_none()).cloned()
        else {
            return;
        };
        if req.words_logged {
            return;
        }
        let Some(node) = self.nodes.get(&req.to) else { return };
        let waiting: HashSet<ReqId> = waiting_inbox(node, &self.requests)
            .into_iter()
            .filter_map(|item| match item {
                InboxItem::Request(id) if self.requests[&id].from == Party::User => Some(id),
                _ => None,
            })
            .collect();
        let previous = node.log.iter().position(|entry| {
            entry.kind == LogKind::UserIn
                && (entry.req_id == Some(request)
                    || (entry.req_id.is_none() && entry.sent_at(&req.content, req.created_ms)))
        });
        let rewrite = force
            || previous.is_none_or(|pos| {
                node.log[pos].turn_id.is_some()
                    || node.log[pos + 1..].iter().any(|entry| {
                        entry.kind != LogKind::UserIn || entry.req_id.is_none_or(|id| !waiting.contains(&id))
                    })
            });
        if !rewrite {
            return;
        }
        let node = self.nodes.get_mut(&req.to).unwrap();
        node.drop_sent_message(request, &req.content, req.created_ms);
        node.push_log_with(
            LogKind::UserIn,
            req.content,
            LogMeta {
                req_id: Some(request),
                sent_time: Some(req.created_at),
                turn_id: turn,
                turn_req: turn.and(Some(request)),
                ..Default::default()
            },
        );
        // A queued message can leave while another turn is running; it belongs to no turn.
        node.log.last_mut().unwrap().turn_id = turn;
    }

    pub(super) fn queued_requests(&self, node: u64) -> Vec<ReqId> {
        self.nodes
            .get(&node)
            .into_iter()
            .flat_map(|node| node.inbox.iter())
            .filter_map(|item| match item {
                InboxItem::Request(id) if self.requests.get(id).is_some_and(|req| req.open) => Some(*id),
                _ => None,
            })
            .collect()
    }

    pub(super) fn log_unstarted_stop(&mut self, node: u64, requests: Vec<ReqId>) {
        for id in requests {
            if self.requests.get(&id).is_some_and(|req| req.open && req.started_ms.is_none() && req.from == Party::User)
            {
                self.record_user_request(id, None, true);
                self.log(node, LogKind::System, format!("요청 #{id} · 시작하기 전에 멈췄어요. 전달되지 않았어요"));
            }
        }
    }
}
