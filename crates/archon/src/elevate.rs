//! How a command becomes root: `sudo` in a terminal, polkit in the store.
//!
//! The store has no terminal to type a password into. With pkexec the desktop's
//! own authentication window asks for it, so Archon never sees the password.
use std::process::Command;

/// Set by the store's worker for the commands it starts.
pub const ELEVATE: &str = "ARCHON_ELEVATE";

pub fn graphical() -> bool {
    std::env::var_os(ELEVATE).is_some_and(|value| value == "pkexec")
}

/// `program` as root. pkexec wants an absolute path.
pub fn command(program: &str) -> Command {
    let mut command;
    if graphical() {
        // The integration tests put a stand-in here; release builds never look.
        let stand_in = if cfg!(debug_assertions) {
            std::env::var_os("ARCHON_TEST_PKEXEC")
        } else {
            None
        };
        command = Command::new(stand_in.unwrap_or_else(|| "/usr/bin/pkexec".into()));
    } else {
        command = Command::new("/usr/bin/sudo");
        command.arg("--");
    }
    command.arg(program);
    command
}

pub fn pacman() -> Command {
    if graphical() {
        let mut command = command("/usr/bin/pacman");
        // one line per package instead of bars that overwrite each other
        command.args(["--noprogressbar", "--color", "never"]);
        return command;
    }
    let mut command = Command::new("sudo");
    command.arg("pacman");
    command
}
