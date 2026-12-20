//! Forwarded services (`protocol::tunnel`): a member lets others use a TCP service from
//! their computer or network through the paired `chalkroom-host` apps.
//!
//! Sharer side: only what the person listed in this tab (`LocalService`) can be shared, and
//! only this tab tells the app an address; `ServiceBoard` decides
//! who is in (nobody without a click, unless the service is open to the room); each allowed
//! member gets its own chan to the app, and a `StreamSet` drops frames for connections
//! that were never opened. Viewer side: a request, then a chan on which the local app
//! listens on a loopback port. Frames travel sealed over the two members' direct link's
//! tunnel channel: never relayed, never logged, nothing stored. Everything ends with the
//! link, the app pairing and the session.

use super::RoomSession;
use crate::agent::AgentEvent;
use crate::state::{LocalService, MyServiceUi, ServiceAccess, ServiceOfferUi, ServicePromptUi, ServicesUi};
use leptos::prelude::{Set, Update};
use protocol::tunnel::{open_frame, seal_frame, Ask, Chans, Frame, FrameKind, ServiceBoard, ServiceEnd, ServiceInfo, StreamSet};
use protocol::{RoomBody, RoomEnvelope, TabToAgent};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Tunnel {
    // Sharer side.
    /// What this tab may share: the person's own list (`set_local_services`).
    local: RefCell<Vec<LocalService>>,
    board: RefCell<ServiceBoard>,
    status_seq: Cell<u64>,
    /// The app's chan for each allowed `(member, service)`.
    forwards: RefCell<Chans>,
    gates: RefCell<HashMap<(String, u8), StreamSet>>,
    /// Services to share again once the app is there (after a rekey, or a resumed app link).
    restore: RefCell<Vec<(u8, bool)>>,
    // Everyone.
    /// Latest `ServiceStatus` of each sharer (ours too), replayed to new neighbors.
    pub(super) envelopes: RefCell<HashMap<String, RoomEnvelope>>,
    offers: RefCell<HashMap<String, (u64, Vec<ServiceInfo>)>>,
    // Viewer side.
    mine: RefCell<HashMap<(String, u8), ServiceAccess>>,
    /// The app's chan for each `(sharer, service)` we may use.
    listens: RefCell<Chans>,
    // Packet counters per member, for this link's tunnel channel.
    sent: RefCell<HashMap<String, u32>>,
    received: RefCell<HashMap<String, u32>>,
}

/// Forward and listen chans share the app's numbering: even and odd.
fn forward_chan(n: u32) -> u32 {
    n * 2
}

fn listen_chan(n: u32) -> u32 {
    n * 2 + 1
}

impl RoomSession {
    /// What can be shared right now: the person's list, while the app is paired.
    fn app_services(&self) -> Vec<LocalService> {
        if self.agent().is_some() {
            self.inner.tunnel.local.borrow().clone()
        } else {
            Vec::new()
        }
    }

    /// The person changed their list (🔌 panel). A service taken off it is no longer shared.
    pub fn set_local_services(&self, list: Vec<LocalService>) {
        let tunnel = &self.inner.tunnel;
        let gone: Vec<u8> = tunnel.board.borrow().status().iter().map(|s| s.id).filter(|id| list.iter().all(|s| s.id != *id)).collect();
        *tunnel.local.borrow_mut() = list;
        for id in gone {
            self.stop_service(id);
        }
        self.refresh_services_ui();
    }

    /// An event of the app link that belongs to forwarding.
    pub(super) fn on_tunnel_agent_event(&self, event: AgentEvent) {
        match event {
            AgentEvent::Ready | AgentEvent::Lost => self.tunnel_agent_changed(),
            AgentEvent::Frame { chan, frame } => self.on_agent_frame(chan, frame),
            AgentEvent::Listening { chan, port } => self.on_agent_listening(chan, port),
            AgentEvent::ChanClosed { chan } => self.on_agent_chan_closed(chan),
        }
    }

    /// The app was paired, lost or taken away: without it nothing can be shared or used.
    pub(super) fn tunnel_agent_changed(&self) {
        let tunnel = &self.inner.tunnel;
        if self.agent().is_some() {
            let again = std::mem::take(&mut *tunnel.restore.borrow_mut());
            for (id, open) in again {
                self.share_service(id, open);
            }
        } else {
            // The app closed every connection with its socket. Remember what was shared: a
            // resumed app link shares it again (members ask or connect again).
            let shared: Vec<(u8, bool)> = tunnel.board.borrow().status().iter().map(|s| (s.id, s.open)).collect();
            if !shared.is_empty() {
                *tunnel.restore.borrow_mut() = shared;
            }
            self.stop_all_services();
            let held: Vec<(String, u8)> = tunnel.mine.borrow().keys().cloned().collect();
            for (sharer, service) in &held {
                self.release_service(sharer, *service);
            }
            if !held.is_empty() {
                self.toast("service_end_app");
            }
        }
        self.refresh_services_ui();
    }

    /// The user disconnected the app: nothing comes back by itself.
    pub(super) fn forget_services_to_restore(&self) {
        self.inner.tunnel.restore.borrow_mut().clear();
    }

    /// What the next session shares again after a rekey.
    pub(super) fn services_carry(&self) -> (Vec<(u8, bool)>, Vec<String>) {
        let board = self.inner.tunnel.board.borrow();
        (board.status().iter().map(|s| (s.id, s.open)).collect(), board.blocked())
    }

    pub(super) fn restore_services(&self, carry: (Vec<(u8, bool)>, Vec<String>)) {
        let tunnel = &self.inner.tunnel;
        for member in &carry.1 {
            tunnel.board.borrow_mut().block(member);
        }
        *tunnel.restore.borrow_mut() = carry.0;
    }

    // ---- Sharer side ---------------------------------------------------------------------

    /// Share service `id` of the paired app with the room: ask-first, or open to everyone.
    pub fn share_service(&self, id: u8, open: bool) {
        let Some(spec) = self.app_services().into_iter().find(|s| s.id == id) else {
            return;
        };
        if self.inner.tunnel.board.borrow_mut().share(id, &spec.label, open) {
            self.publish_service_status();
        }
        self.refresh_services_ui();
    }

    pub fn stop_service(&self, id: u8) {
        let members = self.inner.tunnel.board.borrow_mut().stop(id);
        for member in members {
            self.close_forward(&member, id);
            self.send_service_end(&member, id, ServiceEnd::Stopped);
        }
        self.publish_service_status();
        self.refresh_services_ui();
    }

    fn stop_all_services(&self) {
        let ids: Vec<u8> = self.inner.tunnel.board.borrow().status().iter().map(|s| s.id).collect();
        for id in ids {
            self.stop_service(id);
        }
    }

    /// Switch between ask-first and open to the room. Members already in stay in.
    pub fn set_service_open(&self, id: u8, open: bool) {
        let now = js_sys::Date::now() as u64;
        let let_in = self.inner.tunnel.board.borrow_mut().set_open(id, open, now);
        for member in let_in {
            self.start_forward(&member, id);
        }
        self.publish_service_status();
        self.refresh_services_ui();
    }

    pub fn allow_service(&self, id: u8, member: &str) {
        let now = js_sys::Date::now() as u64;
        // Only a member we still hold a direct link with.
        let linked = self.link(member).is_some_and(|l| l.is_open());
        let outcome = if linked { self.inner.tunnel.board.borrow_mut().allow(id, member, now) } else { Err(ServiceEnd::Stopped) };
        match outcome {
            Ok(()) => self.start_forward(member, id),
            Err(reason) => {
                self.inner.tunnel.board.borrow_mut().remove(id, member);
                self.send_service_end(member, id, reason);
            }
        }
        self.publish_service_status();
        self.refresh_services_ui();
    }

    pub fn deny_service(&self, id: u8, member: &str) {
        self.end_service_grant(member, id, Some(ServiceEnd::Denied));
    }

    pub fn revoke_service(&self, id: u8, member: &str) {
        self.end_service_grant(member, id, Some(ServiceEnd::Revoked));
    }

    /// Block `member` from every service of ours, for the rest of the session.
    pub fn block_service_member(&self, member: &str) {
        let lost = self.inner.tunnel.board.borrow_mut().block(member);
        for id in lost {
            self.close_forward(member, id);
            self.send_service_end(member, id, ServiceEnd::Blocked);
        }
        self.publish_service_status();
        self.refresh_services_ui();
    }

    pub fn unblock_service_member(&self, member: &str) {
        self.inner.tunnel.board.borrow_mut().unblock(member);
        self.refresh_services_ui();
    }

    /// Take `member` off service `id`; `reason`: tell them why (`None`: they know).
    fn end_service_grant(&self, member: &str, id: u8, reason: Option<ServiceEnd>) {
        if !self.inner.tunnel.board.borrow_mut().remove(id, member) {
            return;
        }
        self.close_forward(member, id);
        if let Some(reason) = reason {
            self.send_service_end(member, id, reason);
        }
        self.publish_service_status();
        self.refresh_services_ui();
    }

    fn send_service_end(&self, member: &str, service: u8, reason: ServiceEnd) {
        self.send_direct(member, RoomBody::ServiceGrant { to: member.to_string(), service, allowed: false, reason: Some(reason) });
    }

    /// `member` is allowed on `id`: give them a chan to the app and tell them.
    fn start_forward(&self, member: &str, id: u8) {
        let tunnel = &self.inner.tunnel;
        let Some(agent) = self.agent() else {
            return;
        };
        // The address comes from our own list only: a member names a service by its id.
        let Some(target) = tunnel.local.borrow().iter().find(|s| s.id == id).map(|s| s.target.clone()) else {
            return;
        };
        let (chan, _) = tunnel.forwards.borrow_mut().open(member, id);
        agent.send(&TabToAgent::Forward { chan: forward_chan(chan), target });
        tunnel.gates.borrow_mut().insert((member.to_string(), id), StreamSet::default());
        self.send_direct(member, RoomBody::ServiceGrant { to: member.to_string(), service: id, allowed: true, reason: None });
    }

    fn close_forward(&self, member: &str, id: u8) {
        let tunnel = &self.inner.tunnel;
        tunnel.gates.borrow_mut().remove(&(member.to_string(), id));
        if let Some(chan) = tunnel.forwards.borrow_mut().close(member, id) {
            if let Some(agent) = self.agent() {
                agent.send(&TabToAgent::CloseChan { chan: forward_chan(chan) });
            }
        }
    }

    fn publish_service_status(&self) {
        let tunnel = &self.inner.tunnel;
        let services = tunnel.board.borrow().status();
        // Nothing to announce for a tab that never shared a service.
        if services.is_empty() && tunnel.status_seq.get() == 0 {
            return;
        }
        let seq = tunnel.status_seq.get() + 1;
        tunnel.status_seq.set(seq);
        if let Some(envelope) = self.publish(RoomBody::ServiceStatus { seq, services }) {
            // Ours too: a member who joins later hears it from whoever they link with first.
            tunnel.envelopes.borrow_mut().insert(self.inner.me.clone(), envelope);
        }
    }

    pub(super) fn on_service_request(&self, author: &str, service: u8) {
        let now = js_sys::Date::now() as u64;
        let answer = if self.agent().is_some() {
            self.inner.tunnel.board.borrow_mut().request(service, author, now)
        } else {
            Ask::Refused(ServiceEnd::Stopped)
        };
        match answer {
            Ask::Granted => {
                self.start_forward(author, service);
                self.publish_service_status();
            }
            Ask::Waiting => {
                // Chime and "(n)" in the title, like a mention: someone is waiting for an answer.
                self.inner.signals.mention.update(|n| *n += 1);
            }
            Ask::Refused(reason) => self.send_service_end(author, service, reason),
        }
        self.refresh_services_ui();
    }

    pub(super) fn on_service_release(&self, author: &str, service: u8) {
        self.end_service_grant(author, service, None);
    }

    // ---- Viewer side -----------------------------------------------------------------------

    /// Ask `sharer` for their service (an open one answers at once).
    pub fn request_service(&self, sharer: &str, service: u8) {
        if self.agent().is_none() {
            self.toast("service_needs_app");
            return;
        }
        if !self.send_direct(sharer, RoomBody::ServiceRequest { to: sharer.to_string(), service }) {
            self.toast("service_needs_link");
            return;
        }
        self.inner.tunnel.mine.borrow_mut().insert((sharer.to_string(), service), ServiceAccess::Requested);
        self.refresh_services_ui();
    }

    /// Give our place on `sharer`'s service back (or drop a request still waiting).
    pub fn release_service(&self, sharer: &str, service: u8) {
        if self.forget_my_service(sharer, service) {
            self.send_direct(sharer, RoomBody::ServiceRelease { to: sharer.to_string(), service });
        }
        self.refresh_services_ui();
    }

    /// Drop what we hold on `sharer`'s service and close the local port.
    fn forget_my_service(&self, sharer: &str, service: u8) -> bool {
        let tunnel = &self.inner.tunnel;
        let had = tunnel.mine.borrow_mut().remove(&(sharer.to_string(), service)).is_some();
        if let Some(chan) = tunnel.listens.borrow_mut().close(sharer, service) {
            if let Some(agent) = self.agent() {
                agent.send(&TabToAgent::CloseChan { chan: listen_chan(chan) });
            }
        }
        had
    }

    pub(super) fn on_service_grant(&self, author: &str, service: u8, allowed: bool, reason: Option<ServiceEnd>) {
        let tunnel = &self.inner.tunnel;
        let key = (author.to_string(), service);
        let known = tunnel.mine.borrow().contains_key(&key);
        if !known {
            if allowed {
                // We never asked: give it straight back.
                self.send_direct(author, RoomBody::ServiceRelease { to: author.to_string(), service });
            }
            return;
        }
        if allowed {
            let Some(agent) = self.agent() else {
                self.release_service(author, service);
                return;
            };
            let (chan, new) = tunnel.listens.borrow_mut().open(author, service);
            if new {
                agent.send(&TabToAgent::Listen { chan: listen_chan(chan) });
                tunnel.mine.borrow_mut().insert(key, ServiceAccess::Starting);
            }
        } else {
            self.forget_my_service(author, service);
            self.toast(match reason {
                Some(ServiceEnd::Denied) => "service_end_denied",
                Some(ServiceEnd::Revoked) => "service_end_revoked",
                Some(ServiceEnd::Full) => "service_end_full",
                Some(ServiceEnd::Blocked) => "service_end_blocked",
                Some(ServiceEnd::Idle) => "service_end_idle",
                Some(ServiceEnd::Stopped) | None => "service_end_stopped",
            });
        }
        self.refresh_services_ui();
    }

    pub(super) fn on_service_status(&self, envelope: &RoomEnvelope) {
        let RoomBody::ServiceStatus { seq, services } = &envelope.body else {
            return;
        };
        let author = envelope.author.as_str();
        let tunnel = &self.inner.tunnel;
        if author == self.inner.me || tunnel.offers.borrow().get(author).is_some_and(|(known, _)| *known >= *seq) {
            return;
        }
        tunnel.envelopes.borrow_mut().insert(author.to_string(), envelope.clone());
        let news = {
            let offers = tunnel.offers.borrow();
            let known = offers.get(author).map(|(_, list)| list.as_slice()).unwrap_or_default();
            services.iter().any(|s| !known.iter().any(|k| k.id == s.id))
        };
        tunnel.offers.borrow_mut().insert(author.to_string(), (*seq, services.clone()));
        // What we held on a service that is no longer shared is over.
        let ended: Vec<u8> = tunnel
            .mine
            .borrow()
            .keys()
            .filter(|(sharer, id)| sharer == author && !services.iter().any(|s| s.id == *id))
            .map(|(_, id)| *id)
            .collect();
        for id in &ended {
            self.forget_my_service(author, *id);
        }
        if !ended.is_empty() {
            self.toast("service_end_stopped");
        } else if news {
            self.toast("service_offered");
        }
        self.refresh_services_ui();
    }

    // ---- Frames ----------------------------------------------------------------------------

    /// Seal `frame` for `member` and send it over our direct link.
    fn send_tunnel_frame(&self, member: &str, service: u8, to_viewer: bool, frame: &Frame) -> bool {
        let Some(link) = self.link(member) else {
            return false;
        };
        let tunnel = &self.inner.tunnel;
        let seq = tunnel.sent.borrow().get(member).copied().unwrap_or(0);
        let Some(packet) = seal_frame(&self.inner.key, &self.inner.me, member, seq, service, to_viewer, frame) else {
            return false;
        };
        if !link.send_tunnel(&packet) {
            return false;
        }
        tunnel.sent.borrow_mut().insert(member.to_string(), seq.wrapping_add(1));
        true
    }

    /// A packet on `from`'s tunnel channel.
    pub(super) fn on_tunnel_packet(&self, from: &str, packet: &[u8]) {
        let tunnel = &self.inner.tunnel;
        let expected = tunnel.received.borrow().get(from).copied().unwrap_or(0);
        let Some((service, to_viewer, frame)) = open_frame(&self.inner.key, from, &self.inner.me, expected, packet) else {
            return;
        };
        tunnel.received.borrow_mut().insert(from.to_string(), expected.wrapping_add(1));
        let Some(agent) = self.agent() else {
            return;
        };
        if to_viewer {
            // From a sharer: only for a service we were allowed on.
            if let Some(chan) = tunnel.listens.borrow().chan(from, service) {
                agent.send_frame(listen_chan(chan), &frame);
            }
            return;
        }
        // From a member using our service: only one who is allowed, only streams they opened.
        let key = (from.to_string(), service);
        let passes = tunnel.board.borrow().allowed(service, from)
            && tunnel.gates.borrow_mut().get_mut(&key).is_some_and(|gate| gate.from_opener(&frame));
        let chan = tunnel.forwards.borrow().chan(from, service);
        match chan.filter(|_| passes) {
            Some(chan) => {
                agent.send_frame(forward_chan(chan), &frame);
            }
            None if frame.kind == FrameKind::Open => {
                self.send_tunnel_frame(from, service, true, &Frame::close(frame.stream));
            }
            None => {}
        }
    }

    /// A frame from our app: on to the member at the other end of its chan.
    fn on_agent_frame(&self, chan: u32, frame: Frame) {
        let tunnel = &self.inner.tunnel;
        if chan % 2 == 1 {
            let peer = tunnel.listens.borrow().peer(chan / 2).map(|(who, service)| (who.to_string(), service));
            if let Some((sharer, service)) = peer {
                let ready = matches!(tunnel.mine.borrow().get(&(sharer.clone(), service)), Some(ServiceAccess::Ready(_)));
                if ready {
                    self.send_tunnel_frame(&sharer, service, false, &frame);
                }
            }
            return;
        }
        let peer = tunnel.forwards.borrow().peer(chan / 2).map(|(who, service)| (who.to_string(), service));
        let Some((member, service)) = peer else {
            return;
        };
        let passes = tunnel.gates.borrow_mut().get_mut(&(member.clone(), service)).is_some_and(|gate| gate.from_answerer(&frame));
        if passes {
            self.send_tunnel_frame(&member, service, true, &frame);
        }
    }

    fn on_agent_listening(&self, chan: u32, port: u16) {
        let tunnel = &self.inner.tunnel;
        let peer = tunnel.listens.borrow().peer(chan / 2).map(|(who, service)| (who.to_string(), service));
        if let Some(key) = peer.filter(|_| chan % 2 == 1) {
            if let Some(access) = tunnel.mine.borrow_mut().get_mut(&key) {
                *access = ServiceAccess::Ready(port);
            }
            self.refresh_services_ui();
        }
    }

    /// The app can't serve a chan: no port to listen on, or a service it doesn't have.
    fn on_agent_chan_closed(&self, chan: u32) {
        let tunnel = &self.inner.tunnel;
        if chan % 2 == 1 {
            let peer = tunnel.listens.borrow().peer(chan / 2).map(|(who, service)| (who.to_string(), service));
            if let Some((sharer, service)) = peer {
                self.release_service(&sharer, service);
                self.toast("service_end_app");
            }
        } else {
            let peer = tunnel.forwards.borrow().peer(chan / 2).map(|(who, service)| (who.to_string(), service));
            if let Some((member, service)) = peer {
                self.end_service_grant(&member, service, Some(ServiceEnd::Stopped));
            }
        }
    }

    // ---- Lifecycle -------------------------------------------------------------------------

    /// The link to `pk` is gone: what they held on our services ends, and what we held on theirs.
    pub(super) fn on_tunnel_peer_lost(&self, pk: &str) {
        let tunnel = &self.inner.tunnel;
        let lost = tunnel.board.borrow_mut().remove_member(pk);
        for id in &lost {
            self.close_forward(pk, *id);
        }
        if !lost.is_empty() {
            self.publish_service_status();
        }
        let held: Vec<u8> = tunnel.mine.borrow().keys().filter(|(sharer, _)| sharer == pk).map(|(_, id)| *id).collect();
        for id in &held {
            self.forget_my_service(pk, *id);
        }
        if !held.is_empty() {
            self.toast("service_end_link");
        }
        // A new link counts its packets from zero.
        tunnel.sent.borrow_mut().remove(pk);
        tunnel.received.borrow_mut().remove(pk);
        self.refresh_services_ui();
    }

    /// `pk` left the room: their offers go with them.
    pub(super) fn on_tunnel_member_gone(&self, pk: &str) {
        let tunnel = &self.inner.tunnel;
        tunnel.offers.borrow_mut().remove(pk);
        tunnel.envelopes.borrow_mut().remove(pk);
        self.refresh_services_ui();
    }

    /// Members whose place lapsed without a connection give it back.
    pub(super) fn tunnel_tick(&self) {
        let tunnel = &self.inner.tunnel;
        if tunnel.board.borrow().is_empty() {
            return;
        }
        let now = js_sys::Date::now() as u64;
        let busy: Vec<(String, u8)> = tunnel.gates.borrow().iter().filter(|(_, gate)| !gate.is_empty()).map(|(key, _)| key.clone()).collect();
        for (member, id) in busy {
            tunnel.board.borrow_mut().touch(id, &member, now);
        }
        let idle = tunnel.board.borrow_mut().expire_idle(now);
        for (id, member) in &idle {
            self.close_forward(member, *id);
            self.send_service_end(member, *id, ServiceEnd::Idle);
        }
        if !idle.is_empty() {
            self.publish_service_status();
            self.refresh_services_ui();
        }
    }

    /// Leaving the room: stop sharing, give back what we use, close every chan with the app.
    pub(super) fn end_tunnel(&self) {
        let tunnel = &self.inner.tunnel;
        self.stop_all_services();
        let held: Vec<(String, u8)> = tunnel.mine.borrow().keys().cloned().collect();
        for (sharer, service) in held {
            self.release_service(&sharer, service);
        }
        if let Some(agent) = self.agent() {
            let chans = tunnel.forwards.borrow_mut().clear().into_iter().map(forward_chan);
            let chans: Vec<u32> = chans.chain(tunnel.listens.borrow_mut().clear().into_iter().map(listen_chan)).collect();
            for chan in chans {
                agent.send(&TabToAgent::CloseChan { chan });
            }
        }
        tunnel.gates.borrow_mut().clear();
    }

    pub(super) fn refresh_services_ui(&self) {
        let tunnel = &self.inner.tunnel;
        let board = tunnel.board.borrow();
        let status = board.status();
        let specs = self.app_services();
        let label_of = |id: u8| specs.iter().find(|s| s.id == id).map(|s| s.label.clone()).unwrap_or_default();
        let mine = specs
            .iter()
            .map(|spec| {
                let shared = status.iter().find(|s| s.id == spec.id);
                MyServiceUi {
                    id: spec.id,
                    label: spec.label.clone(),
                    target: spec.target.clone(),
                    shared: shared.map(|s| s.open),
                    users: shared.map(|s| s.users.clone()).unwrap_or_default(),
                }
            })
            .collect();
        let prompts = board
            .waiting()
            .into_iter()
            .map(|(service, member)| ServicePromptUi { service, label: label_of(service), member })
            .collect();
        let held = tunnel.mine.borrow();
        let mut offers: Vec<ServiceOfferUi> = tunnel
            .offers
            .borrow()
            .iter()
            .flat_map(|(sharer, (_, services))| {
                let linked = self.link(sharer).is_some_and(|l| l.is_open());
                let held = &held;
                services.iter().map(move |s| ServiceOfferUi {
                    sharer: sharer.clone(),
                    id: s.id,
                    label: s.label.clone(),
                    open: s.open,
                    users: s.users.len(),
                    linked,
                    access: held.get(&(sharer.clone(), s.id)).copied().unwrap_or_default(),
                })
            })
            .collect();
        offers.sort_by(|a, b| (&a.sharer, a.id).cmp(&(&b.sharer, b.id)));
        self.inner.signals.services.set(ServicesUi { app: self.agent().is_some(), mine, prompts, blocked: board.blocked(), offers });
    }
}
