//! chalkroom-host: lets the members you allow in chalkroom control this computer's mouse, keyboard
//! and game controllers while you share your screen. Your chalkroom tab connects to it over
//! `ws://127.0.0.1` after you type the code it shows; it injects only what the tab forwards
//! from members you granted control, and releases everything when control ends. It can also
//! forward the services the user names in that tab to members the user allows, and reach
//! services other members forward (`tunnel.rs`). It takes no options: everything is chosen
//! in the tab.

pub mod config;
pub mod engine;
pub mod geometry;
pub mod inject;
pub mod keymap;
pub mod monitors;
pub mod pad_map;
pub mod pairing;
pub mod server;
#[cfg(target_os = "linux")]
pub mod setup;
pub mod status;
pub mod stop;
pub mod tunnel;

pub use config::AgentConfig;
pub use server::{router, AgentState};

use engine::{Engine, EngineHandle};
use inject::mock::Recording;
use std::sync::Arc;
use tokio::sync::mpsc;

pub struct Agent {
    pub state: Arc<AgentState>,
    pub engine: EngineHandle,
}

/// Start the input engine thread and route its events. Call inside a tokio runtime.
pub fn start(
    cfg: AgentConfig,
    engine: Engine,
    fixed_code: Option<String>,
    recording: Option<Recording>,
    status: mpsc::UnboundedSender<String>,
) -> Agent {
    let caps = engine.caps().to_agent_caps();
    let (tunnels, mut frames) = tunnel::Tunnels::new();
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let handle = engine::spawn(engine, events_tx);
    let state = AgentState::new(cfg, caps, handle.clone(), tunnels, fixed_code, recording, status);
    let dispatch = state.clone();
    tokio::spawn(async move {
        while let Some(event) = events_rx.recv().await {
            dispatch.engine_event(event);
        }
    });
    // Frames from forwarded connections go to the paired tab, in order.
    let to_tab = state.clone();
    tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            to_tab.send_frame(frame);
        }
    });
    Agent { state, engine: handle }
}
