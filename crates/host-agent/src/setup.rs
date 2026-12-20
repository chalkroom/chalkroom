//! Starting with nothing to type: the one-time Linux setup offered by the app itself, and a
//! terminal window when the app was started without one (a double-click). Linux only; on
//! Windows a double-click already opens a console and input needs no setup.

use std::io::{IsTerminal, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

const RULES: &str = include_str!("../dist/60-chalkroom-host.rules");
const MODULES: &str = include_str!("../dist/uinput.conf");
const RULES_PATH: &str = "/etc/udev/rules.d/60-chalkroom-host.rules";
const MODULES_PATH: &str = "/etc/modules-load.d/chalkroom-host.conf";
/// Set for the copy of ourselves started inside a terminal window (never twice).
pub const IN_WINDOW: &str = "CHALKROOM_HOST_IN_WINDOW";

/// Whether this user can create virtual input devices.
pub fn input_ready() -> bool {
    std::fs::OpenOptions::new().write(true).open("/dev/uinput").is_ok()
}

/// What root runs once: the same two files `install.sh` installs, then apply them. The
/// files' text is fixed at build time; nothing from the environment goes into it.
pub fn script() -> String {
    format!(
        "set -eu\numask 022\nmkdir -p /etc/udev/rules.d /etc/modules-load.d\n\
         cat > {RULES_PATH} <<'CHALKROOM_HOST_EOF'\n{}\nCHALKROOM_HOST_EOF\n\
         cat > {MODULES_PATH} <<'CHALKROOM_HOST_EOF'\n{}\nCHALKROOM_HOST_EOF\n\
         modprobe uinput\nudevadm control --reload-rules\nudevadm trigger --sysname-match=uinput\n\
         udevadm settle --timeout=5 || true\n",
        RULES.trim_end(),
        MODULES.trim_end()
    )
}

/// Mouse, keyboard and controllers need /dev/uinput. When this user can't open it, say
/// what is missing and offer to set it up now (sudo asks for the password; chalkroom-host
/// itself never runs as root). Returns whether input is ready afterwards.
pub fn offer_input_setup() -> bool {
    if input_ready() {
        return true;
    }
    if !std::io::stdin().is_terminal() {
        return false;
    }
    println!("One-time setup: to move the mouse and type for the people you allow, chalkroom-host");
    println!("needs permission to create a virtual mouse, keyboard and controllers on this computer.");
    println!("It installs two small files ({RULES_PATH}");
    println!("and {MODULES_PATH}); your password is asked once.");
    print!("Press Enter to set it up now, or type n and Enter to skip (sharing services still works): ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).is_err() || answer.trim().to_ascii_lowercase().starts_with('n') {
        println!("Skipped. Start chalkroom-host again whenever you want to set it up.");
        return false;
    }
    let ran = Command::new("sudo").args(["sh", "-c", &script()]).status();
    match ran {
        Ok(status) if status.success() => {}
        Ok(_) => {
            println!("The setup did not finish. Mouse and keyboard stay unavailable for now.");
            return false;
        }
        Err(_) => {
            println!("sudo isn't available here. As root, create the two files (see README.txt), then start chalkroom-host again.");
            return false;
        }
    }
    // The permission reaches the logged-in user a moment after the rule is applied.
    for _ in 0..20 {
        if input_ready() {
            println!("Done.");
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    println!("Installed. Log out and back in once, then start chalkroom-host again, for it to take effect.");
    false
}

/// Started without any terminal (a double-click in a file manager) on a desktop: open a
/// terminal window running this same program, so the code can be read. Returns whether
/// one was opened (this process should then exit).
pub fn reopen_in_terminal() -> bool {
    let no_terminal = !std::io::stdin().is_terminal() && !std::io::stdout().is_terminal() && !std::io::stderr().is_terminal();
    let desktop = std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if !no_terminal || !desktop || std::env::var_os(IN_WINDOW).is_some() {
        return false;
    }
    let Ok(me) = std::env::current_exe() else {
        return false;
    };
    terminal_commands().iter().any(|(terminal, flag)| {
        Command::new(terminal)
            .args(flag.iter())
            .arg(&me)
            .env(IN_WINDOW, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    })
}

/// Terminal emulators and how each takes a program to run, most general first.
fn terminal_commands() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("x-terminal-emulator", Some("-e")),
        ("gnome-terminal", Some("--")),
        ("ptyxis", Some("--")),
        ("kgx", Some("-e")),
        ("konsole", Some("-e")),
        ("xfce4-terminal", Some("-x")),
        ("alacritty", Some("-e")),
        ("kitty", None),
        ("foot", None),
        ("xterm", Some("-e")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_setup_script_installs_exactly_the_shipped_files() {
        let script = script();
        assert!(script.starts_with("set -eu\n"));
        assert!(script.contains(RULES.trim_end()) && script.contains(MODULES.trim_end()));
        assert!(RULES.contains("uaccess"), "access for whoever is logged in at the seat, nobody else");
        assert_eq!(script.matches("<<'CHALKROOM_HOST_EOF'").count(), 2, "quoted: nothing in the files is expanded");
        assert!(!RULES.contains("CHALKROOM_HOST_EOF") && !MODULES.contains("CHALKROOM_HOST_EOF"));
        // Run it against a scratch directory, with the system commands stubbed out: the two
        // files come out byte for byte as shipped.
        let dir = std::env::temp_dir().join(format!("chalkroom-host-setup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.to_str().unwrap();
        let sandboxed = format!("modprobe() {{ :; }}\nudevadm() {{ :; }}\n{}", script.replace("/etc/", &format!("{root}/etc/")));
        let ran = Command::new("sh").args(["-c", &sandboxed]).status().unwrap();
        assert!(ran.success());
        let read = |path: &str| std::fs::read_to_string(dir.join(path.trim_start_matches('/'))).unwrap();
        // (The rule's own comment names /etc, which the scratch run rewrote too.)
        assert_eq!(read(RULES_PATH).trim_end(), RULES.trim_end().replace("/etc/", &format!("{root}/etc/")));
        assert_eq!(read(MODULES_PATH).trim_end(), MODULES.trim_end().replace("/etc/", &format!("{root}/etc/")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
