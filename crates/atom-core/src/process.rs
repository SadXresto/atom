//! Child-process helpers.
//!
//! The desktop shell is a GUI binary (`windows_subsystem = "windows"`), so on
//! Windows every console program ATOM spawns would open its own console window.
//! Tool probes are refreshed on a timer, which made those windows flash over the
//! app again and again. Every child ATOM starts goes through these helpers so
//! that stays invisible: output still arrives on the pipes, only the window is
//! suppressed.

use std::process::Command as StdCommand;
use tokio::process::Command as TokioCommand;

/// `CREATE_NO_WINDOW` from the Windows process creation flags.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Keep a child process from opening a console window.
pub fn hide_console(command: &mut StdCommand) -> &mut StdCommand {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Keep a child process from opening a console window.
pub fn hide_console_async(command: &mut TokioCommand) -> &mut TokioCommand {
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_keeps_the_command_usable() {
        let mut command = StdCommand::new("atom-definitely-not-a-real-binary");
        command.arg("--version");
        let same = hide_console(&mut command);
        assert_eq!(same.get_args().count(), 1);
    }
}
