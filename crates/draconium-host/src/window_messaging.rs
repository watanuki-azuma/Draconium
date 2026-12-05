/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::VecDeque;
use std::rc::{Rc, Weak};

pub(super) const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_PENDING_MESSAGES: usize = 32;

pub(super) fn valid_scope(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone)]
pub(super) struct Endpoint<W> {
    pub window: W,
    pub scope: String,
    pub id: String,
    pub primary: bool,
    alive: Weak<()>,
}

pub(super) struct Message<W> {
    pub from: Endpoint<W>,
    pub to: Endpoint<W>,
    pub topic: String,
    pub json: String,
}

pub(super) struct Broker<W> {
    endpoints: Vec<Endpoint<W>>,
    pending: VecDeque<Message<W>>,
}

impl<W: Copy + Eq> Broker<W> {
    pub fn new() -> Self {
        Self {
            endpoints: Vec::new(),
            pending: VecDeque::new(),
        }
    }

    pub fn revoke(&mut self, window: W) {
        self.endpoints.retain(|e| e.window != window);
        self.pending
            .retain(|m| m.from.window != window && m.to.window != window);
    }

    pub fn register(
        &mut self,
        window: W,
        primary: bool,
        alive: &Rc<()>,
        scope: &str,
        generate_id: impl FnOnce() -> Result<String, &'static str>,
    ) -> Result<String, &'static str> {
        if !valid_scope(scope) {
            return Err("invalid_document_scope");
        }
        self.endpoints.retain(|e| e.alive.upgrade().is_some());
        if let Some(e) = self.source(window, scope) {
            return Ok(e.id.clone());
        }
        self.revoke(window);
        let id = generate_id()?;
        self.endpoints.push(Endpoint {
            window,
            scope: scope.to_owned(),
            id: id.clone(),
            primary,
            alive: Rc::downgrade(alive),
        });
        Ok(id)
    }

    pub fn source(&self, window: W, scope: &str) -> Option<&Endpoint<W>> {
        self.endpoints
            .iter()
            .find(|e| e.window == window && e.scope == scope && e.alive.upgrade().is_some())
    }

    pub fn peers(&self, from: &Endpoint<W>) -> impl Iterator<Item = &Endpoint<W>> {
        let primary = from.primary;
        self.endpoints
            .iter()
            .filter(move |e| e.primary != primary && e.alive.upgrade().is_some())
    }

    pub fn queue(
        &mut self,
        window: W,
        scope: &str,
        peer: &str,
        topic: &str,
        json: &str,
    ) -> Result<(), &'static str> {
        if json.is_empty() || json.len() > MAX_MESSAGE_BYTES {
            return Err("invalid_message_size");
        }
        if self.pending.len() == MAX_PENDING_MESSAGES {
            return Err("window_message_queue_full");
        }
        let from = self
            .source(window, scope)
            .ok_or("window_message_not_connected")?;
        let to = self
            .peers(from)
            .find(|e| e.id == peer)
            .ok_or("window_message_peer_unavailable")?;
        let message = Message {
            from: from.clone(),
            to: to.clone(),
            topic: topic.to_owned(),
            json: json.to_owned(),
        };
        self.pending.push_back(message);
        Ok(())
    }

    pub fn pop(&mut self) -> Option<Message<W>> {
        self.pending.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = "11111111111111111111111111111111";
    const CHILD: &str = "22222222222222222222222222222222";

    #[test]
    fn explicit_peer_and_stale_queue() {
        let (main, child, other_child) = (Rc::new(()), Rc::new(()), Rc::new(()));
        let mut broker = Broker::new();
        broker
            .register(1, true, &main, MAIN, || Ok("main".to_owned()))
            .unwrap();
        broker
            .register(2, false, &child, CHILD, || Ok("child".to_owned()))
            .unwrap();
        broker
            .register(3, false, &other_child, CHILD, || Ok("other".to_owned()))
            .unwrap();
        assert!(broker.queue(2, CHILD, "other", "select", "null").is_err());
        assert!(broker.queue(1, CHILD, "child", "select", "null").is_err());
        broker.queue(1, MAIN, "child", "select", "null").unwrap();
        broker.revoke(2);
        assert!(broker.pop().is_none());
        assert!(broker.queue(1, MAIN, "child", "select", "null").is_err());
        drop(other_child);
        assert!(broker.queue(1, MAIN, "other", "select", "null").is_err());
    }

    #[test]
    fn routes_and_bounds_payload() {
        let (main, child) = (Rc::new(()), Rc::new(()));
        let mut broker = Broker::new();
        broker
            .register(1, true, &main, MAIN, || Ok("main".to_owned()))
            .unwrap();
        broker
            .register(2, false, &child, CHILD, || Ok("child".to_owned()))
            .unwrap();
        assert!(
            broker
                .queue(
                    2,
                    CHILD,
                    "main",
                    "select",
                    &"a".repeat(MAX_MESSAGE_BYTES + 1)
                )
                .is_err()
        );
        for _ in 0..MAX_PENDING_MESSAGES {
            broker.queue(2, CHILD, "main", "select", "null").unwrap();
        }
        assert_eq!(
            broker.queue(2, CHILD, "main", "select", "null"),
            Err("window_message_queue_full")
        );
        let m = broker.pop().unwrap();
        assert_eq!(
            (
                m.from.window,
                m.to.window,
                m.topic.as_str(),
                m.json.as_str()
            ),
            (2, 1, "select", "null")
        );
    }

    #[test]
    fn message_limit_counts_bytes_and_reconnecting_revokes_queued_messages() {
        let (main, child) = (Rc::new(()), Rc::new(()));
        let mut broker = Broker::new();
        broker
            .register(1, true, &main, MAIN, || Ok("main".to_owned()))
            .unwrap();
        broker
            .register(2, false, &child, CHILD, || Ok("old".to_owned()))
            .unwrap();

        let json = format!("\"{}\"", "é".repeat((MAX_MESSAGE_BYTES - 2) / 2));
        assert_eq!(json.len(), MAX_MESSAGE_BYTES);
        assert!(broker.queue(1, MAIN, "old", "select", &json).is_ok());
        assert_eq!(
            broker.queue(1, MAIN, "old", "select", &(json + " ")),
            Err("invalid_message_size")
        );

        let next = "33333333333333333333333333333333";
        broker
            .register(2, false, &child, next, || Ok("new".to_owned()))
            .unwrap();
        assert!(broker.pop().is_none());
        assert!(broker.queue(2, CHILD, "main", "select", "null").is_err());
        assert!(broker.queue(2, next, "main", "select", "null").is_ok());
    }
}
