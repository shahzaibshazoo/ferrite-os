//! `su`: start a shell as another user, with that user's password.

use fe_ulib::env;
use fe_ulib::prelude::*;
use fe_ulib::process::Command;
use fe_util::args;

use crate::auth;
use crate::context::{Context, arguments};
use crate::run::{self, Stops};
use crate::terminal::{Answer, Terminal};

fn spec() -> args::Command {
    args::Command::new("su")
        .about("Start a shell as another user, root by default")
        .usage("su [-] [-c COMMAND] [USER]")
        .flag('l', "login", "Start a login shell, the same as a lone -")
        .option('c', "command", "COMMAND", "Run one command with the shell")
        .positional("USER", "Who to become", 0, 2)
}

fn log(context: &Context, message: &str) {
    if let Err(e) = context.db.log("su", message) {
        eprintln!("su: cannot write the log: {e}");
    }
}

/// Run `su`.
pub fn main(context: &Context, args: &[String]) -> i32 {
    let matches = match arguments(&spec(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let mut words = matches.positionals();
    let mut login = matches.flag("login");
    if words.first().is_some_and(|w| w == "-") {
        login = true;
        words = &words[1..];
    }
    if words.len() > 1 {
        eprintln!("{}", spec().error("too many arguments"));
        return 2;
    }
    let name = words.first().map_or("root", String::as_str);
    if !context.privileged {
        eprintln!("su: must be owned by root and have the set-user-id bit");
        return 1;
    }
    let target = match context.db.user(name) {
        Ok(Some(target)) => target,
        Ok(None) => {
            eprintln!("su: {name}: no such user");
            return 1;
        }
        Err(e) => {
            eprintln!("su: {name}: {e}");
            return 1;
        }
    };
    let caller = context
        .caller()
        .map_or_else(|| context.ruid.to_string(), |u| u.name);

    if context.ruid != 0 {
        let Ok(mut terminal) = Terminal::controlling() else {
            eprintln!("su: a terminal is needed to ask for the password");
            return 1;
        };
        let password = match terminal.ask_secret("Password: ", None) {
            Ok(Answer::Line(password)) => password,
            Ok(_) => return 1,
            Err(e) => {
                eprintln!("su: cannot read the password: {e}");
                return 1;
            }
        };
        match auth::check(context, &target.name, &password) {
            Ok(true) => {}
            Ok(false) => {
                log(context, &format!("FAILED su to {name} by {caller}"));
                auth::pause(context);
                eprintln!("su: authentication failure");
                return 1;
            }
            Err(e) => {
                log(context, &format!("FAILED su to {name} by {caller}: {e}"));
                eprintln!("su: {}", auth::explain(e));
                return 1;
            }
        }
    }

    let term = env::var("TERM").ok();
    let session = match context.db.session(&target, term.as_deref()) {
        Ok(session) => session,
        Err(e) => {
            eprintln!("su: {name}: {e}");
            return 1;
        }
    };
    let mut command = if login {
        session.shell_command()
    } else {
        let mut command = Command::new(session.shell());
        session.apply(&mut command);
        command
    };
    if let Some(text) = matches.value("command") {
        command.arg("-c").arg(text);
    }
    log(context, &format!("{caller} became {name}"));
    match run::run(&mut command, Stops::Follow) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("su: {}: {e}", session.shell());
            1
        }
    }
}
