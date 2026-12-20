//! `chalkroom-host`: run it on the computer whose screen you share (or whose services you
//! share or use), then type its code into chalkroom. It takes no options: which site may
//! connect is settled by where the code is typed, and everything else is chosen in the tab.

use host_agent::config::{built_in_origins, AgentConfig};
use host_agent::engine::Engine;
use host_agent::engine::EngineHandle;
use host_agent::inject::mock::Recorder;
use host_agent::inject::{platform_injector, Injector};
use host_agent::{monitors, router, start, stop};
use protocol::DEFAULT_AGENT_PORT;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

/// For the panic hook: release everything held even if chalkroom-host crashes.
static ENGINE: OnceLock<EngineHandle> = OnceLock::new();

/// Held keys and buttons are released after this long without input from the controller.
const WATCHDOG: Duration = Duration::from_millis(1500);

/// Development and tests only (never needed to use the app): another loopback port.
const PORT_ENV: &str = "CHALKROOM_HOST_PORT";
/// Tests only: this pairing code, never rotated. It also makes the app record input
/// instead of injecting it, so a known code can never drive a real computer.
const TEST_CODE_ENV: &str = "CHALKROOM_HOST_TEST_CODE";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Logs go to stderr and never contain input: only errors and counts.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .init();
    if let Some(arg) = std::env::args().nth(1) {
        println!("chalkroom-host {}", env!("CARGO_PKG_VERSION"));
        if !matches!(arg.as_str(), "-V" | "--version") {
            println!("It takes no options: start it, then type the code it shows into chalkroom");
            println!("(the mouse button while you share your screen, or the plug button). What others");
            println!("may do with this computer is chosen there, and only there.");
        }
        std::process::exit(if matches!(arg.as_str(), "-V" | "--version" | "-h" | "--help") { 0 } else { 2 });
    }
    let test_code = std::env::var(TEST_CODE_ENV).ok().filter(|code| !code.trim().is_empty());
    let testing = test_code.is_some();
    #[cfg(target_os = "linux")]
    if !testing && host_agent::setup::reopen_in_terminal() {
        return Ok(());
    }
    #[cfg(windows)]
    host_agent::inject::windows::use_physical_pixels();

    let interactive = std::io::stdin().is_terminal();
    let port = match std::env::var(PORT_ENV) {
        Ok(value) => match value.trim().parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => fatal(&format!("{PORT_ENV} must be a port number."), 2, interactive),
        },
        Err(_) => DEFAULT_AGENT_PORT,
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) => fatal(&format!("Cannot listen on {addr}: {err}. Is chalkroom-host already running?"), 1, interactive),
    };

    println!("chalkroom-host {}", env!("CARGO_PKG_VERSION"));
    #[cfg(target_os = "linux")]
    if !testing {
        host_agent::setup::offer_input_setup();
    }
    let (injector, recording): (Box<dyn Injector>, _) = if testing {
        let recorder = Recorder::new(4);
        let log = recorder.log.clone();
        (Box::new(recorder), Some(log))
    } else {
        (platform_injector(), None)
    };
    // Recording (tests): no monitor layout, so positions don't depend on the test machine.
    let monitor_source: host_agent::engine::MonitorSource = if testing { Box::new(Vec::new) } else { Box::new(monitors::detect) };
    let engine = Engine::new(injector, monitor_source, None, WATCHDOG);

    let (status_tx, mut status_rx) = mpsc::unbounded_channel::<String>();
    let origins = built_in_origins();
    let cfg = AgentConfig { port, allowed_origins: origins.clone(), test_api: testing, ..AgentConfig::default() };
    let agent = start(cfg, engine, test_code, recording, status_tx);
    let _ = ENGINE.set(agent.engine.clone());
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(engine) = ENGINE.get() {
            engine.shutdown();
        }
        default_hook(info);
    }));
    let caps = agent.state.caps.clone();

    match &caps.mouse_keyboard_error {
        None => println!("Mouse and keyboard: ready"),
        Some(err) => println!("Mouse and keyboard: unavailable: {err}"),
    }
    #[cfg(windows)]
    if !testing && !host_agent::inject::windows::is_elevated() {
        println!("Note: windows of apps running as administrator can't be controlled unless chalkroom-host runs as administrator too.");
    }
    match &caps.pads_error {
        None => println!("Controllers: up to {}", caps.pads),
        Some(err) => println!("Controllers: unavailable: {err}"),
    }
    let shortcut = if testing {
        Err("turned off".to_string())
    } else {
        let state = agent.state.clone();
        stop::watch(move || state.stop(&format!("{} pressed on this computer", stop::STOP_SHORTCUT)))
    };
    let mut ways = Vec::new();
    if shortcut.is_ok() {
        ways.push(format!("{} anywhere", stop::STOP_SHORTCUT));
    }
    if interactive {
        ways.push("Enter here".to_string());
    }
    ways.push("Ctrl+C".to_string());
    ways.push("Stop in chalkroom".to_string());
    println!("Stop everything: {}", ways.join(", "));
    if let Err(why) = shortcut {
        println!("({} shortcut: {why})", stop::STOP_SHORTCUT);
    }
    if origins.is_empty() {
        println!("Open chalkroom in a browser on this computer and type this code there (the mouse button");
        println!("while you share your screen, or the plug button). The site you type it into becomes the");
        println!("only one that can connect. Others in the room can do nothing here until you allow it there.");
    } else {
        println!("Type this code into chalkroom at {} (the mouse button while you share your", origins.join(", "));
        println!("screen, or the plug button). Others in the room can do nothing here until you allow it there.");
    }
    if port != DEFAULT_AGENT_PORT {
        println!("Port: {port} (type it next to the code)");
    }
    if let Some(code) = agent.state.pairing_code() {
        println!("Pairing code: {code}");
    }
    tokio::spawn(async move {
        while let Some(line) = status_rx.recv().await {
            println!("{line}");
        }
    });

    if interactive {
        let state = agent.state.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
                state.stop("Enter pressed on this computer");
                line.clear();
            }
        });
    }

    let state = agent.state.clone();
    let engine = agent.engine.clone();
    axum::serve(listener, router(agent.state.clone()))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            state.stop("chalkroom-host closed");
            engine.shutdown();
        })
        .await?;
    Ok(())
}

/// Print why chalkroom-host can't run and exit. A window opened just for it (a double-click)
/// would close at once, so it waits for Enter first.
fn fatal(message: &str, code: i32, interactive: bool) -> ! {
    eprintln!("{message}");
    let own_window = cfg!(windows) || std::env::var_os("CHALKROOM_HOST_IN_WINDOW").is_some();
    if own_window && interactive {
        eprintln!("Press Enter to close.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    std::process::exit(code)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    // Also when the terminal is closed, or Windows closes the console or logs off.
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match (signal(SignalKind::terminate()), signal(SignalKind::hangup())) {
            (Ok(mut term), Ok(mut hup)) => {
                tokio::select! {
                    _ = term.recv() => {},
                    _ = hup.recv() => {},
                }
            }
            _ => std::future::pending::<()>().await,
        }
    };
    #[cfg(windows)]
    let terminate = async {
        use tokio::signal::windows::{ctrl_close, ctrl_logoff, ctrl_shutdown};
        match (ctrl_close(), ctrl_logoff(), ctrl_shutdown()) {
            (Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) => {
                tokio::select! {
                    _ = close.recv() => {},
                    _ = logoff.recv() => {},
                    _ = shutdown.recv() => {},
                }
            }
            _ => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(any(unix, windows)))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
