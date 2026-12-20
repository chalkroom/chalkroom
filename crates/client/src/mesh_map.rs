//! The mesh map: who is linked with whom, drawn from what members report about their own
//! links (the roster's link graph). Local display only: nothing is sent, nothing is stored,
//! and it shows no addresses, only names and the state of each link.

use crate::i18n::{t, Language};
use crate::state::{LinkUi, LoungeMemberUi, MemberUi, MeshUi};
use leptos::prelude::*;
use std::collections::HashSet;

/// The drawing's own coordinates (the SVG scales to its box).
pub const VIEW: f64 = 400.0;
const CENTER: f64 = VIEW / 2.0;
/// Room for the names around the ring.
const RING_RADIUS: f64 = 128.0;
const LABEL_GAP: f64 = 16.0;

/// Where member `index` of `count` sits: evenly on a ring, the first one (this tab) on top.
/// A single member sits in the middle.
pub fn ring_position(index: usize, count: usize) -> (f64, f64) {
    if count <= 1 {
        return (CENTER, CENTER);
    }
    let angle = -std::f64::consts::FRAC_PI_2 + std::f64::consts::TAU * index as f64 / count as f64;
    (CENTER + RING_RADIUS * angle.cos(), CENTER + RING_RADIUS * angle.sin())
}

/// Where a member's name goes: outside the ring, on its side of the drawing. Returns the
/// position and the SVG `text-anchor`.
pub fn label_position(x: f64, y: f64) -> (f64, f64, &'static str) {
    let (dx, dy) = (x - CENTER, y - CENTER);
    let length = (dx * dx + dy * dy).sqrt();
    if length < 1.0 {
        return (x, y + LABEL_GAP + 12.0, "middle");
    }
    let (lx, ly) = (x + dx / length * LABEL_GAP, y + dy / length * LABEL_GAP + 4.0);
    let anchor = if dx.abs() < RING_RADIUS * 0.25 {
        "middle"
    } else if dx > 0.0 {
        "start"
    } else {
        "end"
    };
    (lx, ly, anchor)
}

/// The node radius that keeps `count` members apart on the ring.
pub fn node_radius(count: usize) -> f64 {
    if count <= 1 {
        return 14.0;
    }
    let spacing = std::f64::consts::TAU * RING_RADIUS / count as f64;
    (spacing * 0.3).clamp(4.0, 14.0)
}

/// How many of the links a full mesh of `members` would have.
pub fn full_mesh_links(members: usize) -> usize {
    members * members.saturating_sub(1) / 2
}

fn node_class(link: &LinkUi) -> &'static str {
    match link {
        LinkUi::Me => "mesh-node mesh-me",
        LinkUi::Direct => "mesh-node mesh-direct",
        LinkUi::Via(_) => "mesh-node mesh-via",
        LinkUi::Connecting => "mesh-node mesh-connecting",
        LinkUi::Away => "mesh-node mesh-away",
    }
}

/// The same words as the member list's `data-link`.
fn link_name(link: &LinkUi) -> &'static str {
    match link {
        LinkUi::Me => "me",
        LinkUi::Direct => "direct",
        LinkUi::Via(_) => "via",
        LinkUi::Connecting => "connecting",
        LinkUi::Away => "away",
    }
}

fn link_key(link: &LinkUi) -> &'static str {
    match link {
        LinkUi::Me => "mesh_state_me",
        LinkUi::Direct => "mesh_state_direct",
        LinkUi::Via(_) => "mesh_state_via",
        LinkUi::Connecting => "mesh_state_connecting",
        LinkUi::Away => "mesh_state_away",
    }
}

/// The map as a modal over the room.
pub fn modal(
    lang: ReadSignal<Language>,
    members: ReadSignal<Vec<MemberUi>>,
    mesh: ReadSignal<MeshUi>,
    lounge: ReadSignal<Vec<LoungeMemberUi>>,
    on_close: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    // The member whose links are highlighted: the one under the pointer, else the one tapped.
    let hovered = RwSignal::new(None::<String>);
    let pinned = RwSignal::new(None::<String>);
    let selected = Memo::new(move |_| hovered.get().or_else(|| pinned.get()));
    let drawing = move || {
        let mut list = members.get();
        // This tab first (on top), the others in the member list's order.
        list.sort_by_key(|m| m.link != LinkUi::Me);
        let mesh = mesh.get();
        let in_voice: HashSet<String> = lounge.with(|l| l.iter().map(|m| m.pubkey.clone()).collect());
        let count = list.len();
        let radius = node_radius(count);
        let spot = |pubkey: &str| list.iter().position(|m| m.pubkey == pubkey).map(|i| ring_position(i, count));
        let me = list.iter().find(|m| m.link == LinkUi::Me).map(|m| m.pubkey.clone());
        let lines = mesh
            .edges
            .iter()
            .filter_map(|(a, b)| {
                let ((x1, y1), (x2, y2)) = (spot(a)?, spot(b)?);
                let mine = me.as_ref().is_some_and(|me| a == me || b == me);
                // Our own link to a member, when it runs through a relay server.
                let relayed = mine && list.iter().any(|m| m.relayed && (m.pubkey == *a || m.pubkey == *b));
                let (a, b) = (a.clone(), b.clone());
                let class = move || {
                    let lit = selected.with(|s| s.as_ref().is_some_and(|s| *s == a || *s == b));
                    let dim = selected.with(|s| s.is_some()) && !lit;
                    format!(
                        "mesh-edge{}{}{}{}",
                        if mine { " mesh-edge-mine" } else { "" },
                        if relayed { " mesh-edge-relayed" } else { "" },
                        if lit { " mesh-edge-lit" } else { "" },
                        if dim { " mesh-edge-dim" } else { "" }
                    )
                };
                Some(view! { <line class=class data-mine=mine.to_string() data-relayed=relayed.to_string() x1=x1 y1=y1 x2=x2 y2=y2 /> })
            })
            .collect_view();
        let nodes = list
            .iter()
            .enumerate()
            .map(|(index, member)| {
                let (x, y) = ring_position(index, count);
                let (lx, ly, anchor) = label_position(x, y);
                let pubkey = member.pubkey.clone();
                let (enter, click) = (pubkey.clone(), pubkey.clone());
                let introducer = mesh.introducers.contains(&member.pubkey);
                let marks = format!(
                    "{}{}{}",
                    if member.is_admin { " 🔑" } else { "" },
                    if introducer { " ⚡" } else { "" },
                    if in_voice.contains(&member.pubkey) { " 🎤" } else { "" }
                );
                let label = format!("{}{marks}", member.name);
                let lit = {
                    let pubkey = pubkey.clone();
                    move || selected.with(|s| s.as_deref() == Some(pubkey.as_str()))
                };
                let class = node_class(&member.link);
                view! {
                    <g
                        class=move || if lit() { "mesh-member mesh-member-lit" } else { "mesh-member" }
                        data-pubkey=pubkey.clone()
                        data-link=link_name(&member.link)
                        data-name=member.name.clone()
                        on:mouseenter=move |_| hovered.set(Some(enter.clone()))
                        on:mouseleave=move |_| hovered.set(None)
                        on:click=move |ev| {
                            ev.stop_propagation();
                            pinned.update(|s| *s = if s.as_deref() == Some(click.as_str()) { None } else { Some(click.clone()) });
                        }
                    >
                        {introducer.then(|| view! { <circle class="mesh-introducer-ring" cx=x cy=y r=radius + 4.0 /> })}
                        <circle class=class cx=x cy=y r=radius />
                        <text class="mesh-label" x=lx y=ly text-anchor=anchor>{label}</text>
                    </g>
                }
            })
            .collect_view();
        view! {
            <svg class="mesh-svg" viewBox=format!("0 0 {VIEW} {VIEW}") role="img">
                <g class="mesh-edges">{lines}</g>
                <g class="mesh-nodes">{nodes}</g>
            </svg>
        }
    };
    // What the selected member's link to us is, in words.
    let detail = move || {
        let pubkey = selected.get()?;
        members.with(|list| {
            let member = list.iter().find(|m| m.pubkey == pubkey)?;
            let links = mesh.with(|mesh| mesh.edges.iter().filter(|(a, b)| *a == pubkey || *b == pubkey).count());
            let state = match &member.link {
                LinkUi::Via(name) => t(lang.get(), link_key(&member.link)).replace("{name}", name),
                LinkUi::Direct if member.relayed => t(lang.get(), "mesh_state_relayed").to_string(),
                other => t(lang.get(), link_key(other)).to_string(),
            };
            Some(format!("{} · {} — {state} · {}", member.name, member.tag, t(lang.get(), "mesh_links_count").replace("{n}", &links.to_string())))
        })
    };
    let summary = move || {
        let count = members.with(|m| m.len());
        let links = mesh.with(|m| m.edges.len());
        t(lang.get(), "mesh_summary")
            .replace("{members}", &count.to_string())
            .replace("{links}", &links.to_string())
            .replace("{max}", &full_mesh_links(count).to_string())
    };
    let legend = move |class: &'static str, key: &'static str| {
        view! {
            <span class="mesh-legend-item">
                <span class=format!("mesh-legend-dot {class}")></span>
                {move || t(lang.get(), key)}
            </span>
        }
    };
    view! {
        <div class="modal-backdrop" on:click=move |_| on_close()>
            <div class="modal-content mesh-modal" on:click=move |ev| { ev.stop_propagation(); pinned.set(None); }>
                <div class="modal-title-row">
                    <h3>{move || t(lang.get(), "mesh_title")}</h3>
                    <button id="mesh-close-btn" class="btn btn-secondary" on:click=move |_| on_close()>"✕"</button>
                </div>
                <p class="relays-desc">{move || t(lang.get(), "mesh_desc")}</p>
                <div class="mesh-box">{drawing}</div>
                <p class="mesh-summary">{summary}</p>
                <p class="mesh-detail" dir="auto">{move || detail().unwrap_or_else(|| t(lang.get(), "mesh_hint").to_string())}</p>
                <div class="mesh-legend">
                    {legend("mesh-me", "mesh_legend_me")}
                    {legend("mesh-direct", "mesh_legend_direct")}
                    {legend("mesh-via", "mesh_legend_via")}
                    {legend("mesh-connecting", "mesh_legend_connecting")}
                    {legend("mesh-away", "mesh_legend_away")}
                    <span class="mesh-legend-item">{move || format!("┄ {}", t(lang.get(), "mesh_legend_relayed"))}</span>
                    <span class="mesh-legend-item">{move || format!("🔑 {}", t(lang.get(), "mesh_legend_admin"))}</span>
                    <span class="mesh-legend-item">{move || format!("⚡ {}", t(lang.get(), "mesh_legend_introducer"))}</span>
                    <span class="mesh-legend-item">{move || format!("🎤 {}", t(lang.get(), "mesh_legend_voice"))}</span>
                </div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_sit_evenly_on_a_ring_inside_the_drawing() {
        assert_eq!(ring_position(0, 1), (CENTER, CENTER));
        let (x, y) = ring_position(0, 4);
        assert!((x - CENTER).abs() < 1e-9 && (y - (CENTER - RING_RADIUS)).abs() < 1e-9);
        let (x, y) = ring_position(1, 4);
        assert!((x - (CENTER + RING_RADIUS)).abs() < 1e-9 && (y - CENTER).abs() < 1e-9);
        for count in [2, 3, 7, 25, 60] {
            let radius = node_radius(count);
            let spots: Vec<_> = (0..count).map(|i| ring_position(i, count)).collect();
            for (i, (x, y)) in spots.iter().enumerate() {
                assert!(*x > radius && *x < VIEW - radius && *y > radius && *y < VIEW - radius);
                // Neighbors never overlap.
                let (nx, ny) = spots[(i + 1) % count];
                let gap = ((x - nx).powi(2) + (y - ny).powi(2)).sqrt();
                assert!(gap > 2.0 * radius, "{count} members: {gap} <= {}", 2.0 * radius);
            }
        }
    }

    #[test]
    fn names_go_outside_the_ring_on_their_side() {
        let top = ring_position(0, 4);
        let right = ring_position(1, 4);
        let left = ring_position(3, 4);
        assert_eq!(label_position(top.0, top.1).2, "middle");
        assert!(label_position(top.0, top.1).1 < top.1 + 5.0);
        let (lx, _, anchor) = label_position(right.0, right.1);
        assert!(lx > right.0 && anchor == "start");
        let (lx, _, anchor) = label_position(left.0, left.1);
        assert!(lx < left.0 && anchor == "end");
        assert_eq!(label_position(CENTER, CENTER).2, "middle");
    }

    #[test]
    fn a_full_mesh_links_every_pair() {
        assert_eq!(full_mesh_links(0), 0);
        assert_eq!(full_mesh_links(1), 0);
        assert_eq!(full_mesh_links(2), 1);
        assert_eq!(full_mesh_links(5), 10);
    }
}
