//! `passwd`: change a password.

use fe_ulib::prelude::*;
use fe_ulib::process;
use fe_ulib::signal::{self, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU};
use fe_users::{Error, PasswordState, Secret, Strength};
use fe_util::args;

use crate::auth;
use crate::context::{self, Context, arguments};
use crate::terminal::{self, Answer, Terminal};

const STOP_SIGNALS: [i32; 3] = [SIGTSTP, SIGTTIN, SIGTTOU];
const COMMIT_SIGNALS: [i32; 7] = [SIGTSTP, SIGTTIN, SIGTTOU, SIGINT, SIGQUIT, SIGHUP, SIGTERM];

fn spec() -> args::Command {
    args::Command::new("passwd")
        .about("Change a password")
        .flag('l', "lock", "Stop the password from working (root)")
        .flag('u', "unlock", "Let a locked password work again (root)")
        .flag(
            None,
            "stdin",
            "Read the new password from standard input (root)",
        )
        .positional("USER", "Whose password, your own by default", 0, 1)
}

fn ignore_signals(signals: &[i32]) {
    for &sig in signals {
        let _ = signal::ignore(sig);
    }
}

/// After the caller's identity and rights have been captured and verified,
/// assume full root credentials (when effective UID is 0) and ignore terminal
/// stop signals so an unprivileged invoker cannot send `SIGSTOP` or `SIGTSTP`
/// while `passwd` reads `/etc/shadow` or holds `/etc/.accounts.lock`.
fn become_root_and_ignore_stops() -> Result<(), String> {
    if process::getuid() == 0 {
        process::setuid(0, 0).map_err(|e| format!("cannot assume root privileges: {e}"))?;
        if process::getruid() != 0
            || process::getuid() != 0
            || process::getrgid() != 0
            || process::getgid() != 0
        {
            return Err("cannot assume root privileges".into());
        }
    }
    ignore_signals(&STOP_SIGNALS);
    Ok(())
}

fn log(context: &Context, message: &str) {
    if let Err(e) = context.db.log("passwd", message) {
        eprintln!("passwd: cannot write the log: {e}");
    }
}

fn line(answer: fe_ulib::Result<Answer>) -> Result<Secret, String> {
    match answer {
        Ok(Answer::Line(line)) => Ok(line),
        Ok(_) => Err("nothing changed".into()),
        Err(e) => Err(format!("cannot read the password: {e}")),
    }
}

/// Ask for the old password, unless root is asking, and twice for the new one.
fn interactive(context: &Context, name: &str) -> Result<Secret, String> {
    let mut terminal =
        Terminal::controlling().map_err(|_| "a terminal is needed to ask for the password")?;
    if context.ruid != 0 {
        let old = line(terminal.ask_secret("Current password: ", None))?;
        // `Terminal::ask_secret` restores `SIGTSTP` to default after prompting.
        ignore_signals(&STOP_SIGNALS);
        match auth::check(context, name, &old) {
            Ok(true) => {}
            Ok(false) => {
                log(context, &format!("wrong current password for {name}"));
                auth::pause(context);
                return Err("authentication failure".into());
            }
            Err(e) => return Err(auth::explain(e)),
        }
    }
    let new = line(terminal.ask_secret("New password: ", None))?;
    ignore_signals(&STOP_SIGNALS);
    fe_users::check_new_password(&new).map_err(|e| e.to_string())?;
    let weak =
        core::str::from_utf8(&new).is_ok_and(|p| fe_users::strength(p, name) == Strength::Weak);
    if weak {
        let _ = terminal.say("This password is easy to guess. A few unrelated words are better.\n");
    }
    let again = line(terminal.ask_secret("Retype new password: ", None))?;
    ignore_signals(&STOP_SIGNALS);
    if *again != *new {
        return Err("the passwords do not match, nothing changed".into());
    }
    Ok(new)
}

fn change(context: &Context, args: &args::Matches) -> Result<&'static str, String> {
    let caller = context.caller();
    let name = match args.positional(0) {
        Some(name) => name.to_string(),
        None => match &caller {
            Some(user) => user.name.clone(),
            None => return Err(format!("user number {} has no account", context.ruid)),
        },
    };
    let (lock, unlock, stdin) = (args.flag("lock"), args.flag("unlock"), args.flag("stdin"));
    if context.ruid != 0 {
        if caller.as_ref().is_none_or(|u| u.name != name) {
            let _ = context::drop_privileges();
            return Err("only root may change the password of somebody else".into());
        }
        if lock || unlock || stdin {
            let _ = context::drop_privileges();
            return Err("only root may use this option".into());
        }
    }
    if !context.privileged {
        return Err("must be owned by root and have the set-user-id bit".into());
    }
    become_root_and_ignore_stops()?;
    let fail = |e: Error| format!("{name}: {e}");
    if context.db.user(&name).map_err(fail)?.is_none() {
        return Err(fail(Error::NoSuchUser));
    }
    let by = caller.map_or_else(|| context.ruid.to_string(), |u| u.name);

    if lock {
        ignore_signals(&COMMIT_SIGNALS);
        context.db.lock_password(&name).map_err(fail)?;
        log(context, &format!("password of {name} locked by {by}"));
        return Ok("Password locked.");
    }
    if unlock {
        ignore_signals(&COMMIT_SIGNALS);
        context.db.unlock_password(&name).map_err(fail)?;
        log(context, &format!("password of {name} unlocked by {by}"));
        return match context.db.password_state(&name).map_err(fail)? {
            PasswordState::Set => Ok("Password unlocked."),
            _ => Ok("Unlocked, but no password is set yet."),
        };
    }
    let new = if stdin {
        let input = terminal::stdin().map_err(|e| format!("standard input: {e}"))?;
        line(terminal::read_line(&input, None))?
    } else {
        interactive(context, &name)?
    };
    ignore_signals(&COMMIT_SIGNALS);
    context.db.set_password(&name, &new).map_err(fail)?;
    log(context, &format!("password of {name} changed by {by}"));
    Ok("Password changed.")
}

/// Run `passwd`.
pub fn main(context: &Context, args: &[String]) -> i32 {
    let matches = match arguments(&spec(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if matches.flag("lock") && matches.flag("unlock") {
        eprintln!("{}", spec().error("--lock and --unlock exclude each other"));
        return 2;
    }
    if (matches.flag("lock") || matches.flag("unlock")) && matches.flag("stdin") {
        eprintln!(
            "{}",
            spec().error("--stdin cannot be combined with --lock or --unlock")
        );
        return 2;
    }
    match change(context, &matches) {
        Ok(done) => {
            println!("{done}");
            0
        }
        Err(message) => {
            eprintln!("passwd: {message}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn become_root_and_ignore_stops_ignores_sigtstp() {
        become_root_and_ignore_stops().unwrap();
        // Sending SIGTSTP to ourselves must not suspend the process.
        process::kill(process::id() as i32, SIGTSTP).unwrap();
        if process::getuid() == 0 {
            assert_eq!(process::getruid(), 0);
            assert_eq!(process::getrgid(), 0);
        }
        for &sig in &STOP_SIGNALS {
            let _ = signal::default(sig);
        }
    }
}
