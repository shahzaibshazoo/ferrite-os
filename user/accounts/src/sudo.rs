//! `sudo`: run a command as root or as another user.

use fe_ulib::prelude::*;
use fe_ulib::process::Command;
use fe_ulib::{env, sys};
use fe_users::{Session, User};
use fe_util::args;
use fe_util::text::shell;

use crate::auth;
use crate::context::{Context, arguments};
use crate::run::{self, Stops};
use crate::terminal::{Answer, Terminal};
use crate::ticket::{Binding, Tickets};

const TICKETS: &str = "/run/sudo";
const TRIES: u32 = 3;

fn spec() -> args::Command {
    args::Command::new("sudo")
        .about("Run a command as root or as another user")
        .flag('i', "login", "Start a login shell of that user")
        .flag('k', "reset-timestamp", "Ask for the password again")
        .option('u', "user", "USER", "Run as USER instead of root")
        .positional("COMMAND", "The command and its arguments", 0, usize::MAX)
        .trailing()
}

fn uptime() -> u64 {
    // Without a clock no ticket counts.
    sys::info().map_or(u64::MAX, |i| i.uptime_ns)
}

fn log(context: &Context, message: &str) {
    if let Err(e) = context.db.log("sudo", message) {
        // Not being able to log is worth knowing, and no reason to lock the
        // administrator out of a machine that may need repair.
        eprintln!("sudo: cannot write the log: {e}");
    }
}

/// Ask for the password of the caller. `Err` holds the exit code.
fn ask(context: &Context, caller: &User) -> Result<(), i32> {
    let Ok(mut terminal) = Terminal::controlling() else {
        eprintln!("sudo: a terminal is needed to ask for the password");
        return Err(1);
    };
    let prompt = format!("[sudo] password for {}: ", caller.name);
    for attempt in 1..=TRIES {
        let password = match terminal.ask_secret(&prompt, None) {
            Ok(Answer::Line(password)) => password,
            Ok(_) => return Err(1),
            Err(e) => {
                eprintln!("sudo: cannot read the password: {e}");
                return Err(1);
            }
        };
        match auth::check(context, &caller.name, &password) {
            Ok(true) => return Ok(()),
            Ok(false) => {
                log(context, &format!("{} : wrong password", caller.name));
                auth::pause(context);
                if attempt < TRIES {
                    eprintln!("Sorry, try again.");
                }
            }
            Err(e) => {
                log(context, &format!("{} : {e}", caller.name));
                eprintln!("sudo: {}", auth::explain(e));
                return Err(1);
            }
        }
    }
    eprintln!("sudo: {TRIES} incorrect password attempts");
    Err(1)
}

/// Check whether the caller is allowed to use `sudo`. `Err` holds the exit code.
fn authorize(context: &Context, caller: &User) -> Result<(), i32> {
    if context.ruid == 0 {
        return Ok(());
    }
    match context.db.is_admin(caller) {
        Ok(true) => Ok(()),
        Ok(false) => {
            log(
                context,
                &format!("{} : NOT in the admin group", caller.name),
            );
            eprintln!(
                "sudo: {} is not in the admin group, this has been logged",
                caller.name
            );
            Err(1)
        }
        Err(e) => {
            eprintln!("sudo: cannot read the groups: {e}");
            Err(1)
        }
    }
}

/// Verify the caller's password or reuse a valid ticket. `Err` holds the exit code.
fn authenticate(context: &Context, caller: &User, reset: bool) -> Result<(), i32> {
    if context.ruid == 0 {
        return Ok(());
    }
    // Trouble with the tickets only means that the password is asked for.
    let tickets = Tickets::open(&context.db.path(TICKETS)).ok();
    let place = Binding::current(context.ruid);
    let memory = tickets.as_ref().zip(place.as_ref());
    if reset
        && let Some((tickets, place)) = memory
        && let Err(e) = tickets.remove(place)
    {
        eprintln!("sudo: cannot forget the password: {e}");
    }
    // A locked account does not keep its rights for the rest of the five
    // minutes.
    let remembered = !reset
        && memory.is_some_and(|(t, p)| t.valid(p, uptime()))
        && context.db.password_state(&caller.name) == Ok(fe_users::PasswordState::Set);
    if !remembered {
        ask(context, caller)?;
    }
    // With -k the answer counts for this command alone.
    if !reset
        && let Some((tickets, place)) = memory
        && let Err(e) = tickets.store(place, uptime())
    {
        eprintln!("sudo: cannot remember the password: {e}");
    }
    Ok(())
}

/// The command to start, with a clean environment for the target user.
fn command(session: &Session, login: bool, words: &[String]) -> Command {
    if login {
        let mut command = session.shell_command();
        if !words.is_empty() {
            command.arg("-c").arg(shell::join(words));
        }
        return command;
    }
    // The working directory stays that of the caller.
    let program = words.first().map_or("", String::as_str);
    let mut command = Command::new(program);
    session.apply(&mut command);
    command.args(words.iter().skip(1));
    command
}

/// Run `sudo`.
pub fn main(context: &Context, args: &[String]) -> i32 {
    let matches = match arguments(&spec(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let words = matches.positionals();
    let (login, reset) = (matches.flag("login"), matches.flag("reset-timestamp"));
    if !context.privileged {
        eprintln!("sudo: must be owned by root and have the set-user-id bit");
        return 1;
    }
    if words.is_empty() && !login {
        if !reset {
            eprintln!("{}", spec().error("a command is needed"));
            return 2;
        }
        // `sudo -k` alone forgets.
        if let Ok(tickets) = Tickets::open(&context.db.path(TICKETS))
            && let Some(place) = Binding::current(context.ruid)
            && let Err(e) = tickets.remove(&place)
        {
            eprintln!("sudo: cannot forget the password: {e}");
            return 1;
        }
        return 0;
    }
    let Some(caller) = context.caller() else {
        eprintln!("sudo: user number {} has no account", context.ruid);
        return 1;
    };
    if let Err(code) = authorize(context, &caller) {
        return code;
    }
    let name = matches.value("user").unwrap_or("root");
    let target = match context.db.user(name) {
        Ok(Some(target)) => target,
        Ok(None) => {
            eprintln!("sudo: {name}: no such user");
            return 1;
        }
        Err(e) => {
            eprintln!("sudo: {name}: {e}");
            return 1;
        }
    };
    if let Err(code) = authenticate(context, &caller, reset) {
        return code;
    }

    let term = env::var("TERM").ok();
    let mut session = match context.db.session(&target, term.as_deref()) {
        Ok(session) => session,
        Err(e) => {
            eprintln!("sudo: {name}: {e}");
            return 1;
        }
    };
    session.set_var("SUDO_USER", &caller.name);
    session.set_var("SUDO_UID", &context.ruid.to_string());
    session.set_var("SUDO_GID", &context.rgid.to_string());

    let shown = if words.is_empty() {
        session.shell().to_string()
    } else {
        shell::join(words)
    };
    let directory = env::current_dir().unwrap_or_else(|_| "?".into());
    log(
        context,
        &format!(
            "{} : PWD={directory} ; USER={name} ; COMMAND={shown}",
            caller.name
        ),
    );
    match run::run(&mut command(&session, login, words), Stops::Follow) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("sudo: {shown}: {e}");
            1
        }
    }
}
