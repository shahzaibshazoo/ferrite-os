//! `checkpass`: tell whether standard input holds the password of the calling
//! user. Lock screens run as the user, who cannot read `/etc/shadow`.

use fe_ulib::fs::File;
use fe_ulib::prelude::*;
use fe_users::Error;
use fe_util::args;

use crate::auth;
use crate::context::{Context, arguments};
use crate::terminal::{Answer, Terminal, read_line};

fn spec() -> args::Command {
    args::Command::new("checkpass")
        .about("Check your own password, one line from standard input")
        .after_help("Ends with 0 if it is right and with 1 if not.")
}

fn password() -> fe_ulib::Result<Answer> {
    // Typed by hand it must not show.
    if let Ok(mut terminal) = Terminal::standard() {
        return terminal.ask_secret("Password: ", None);
    }
    read_line(&mut File::open("/dev/stdin")?, None)
}

/// Run `checkpass`.
pub fn main(context: &Context, args: &[String]) -> i32 {
    if let Err(code) = arguments(&spec(), args) {
        return code;
    }
    if !context.privileged {
        eprintln!("checkpass: must be owned by root and have the set-user-id bit");
        return 1;
    }
    let password = match password() {
        Ok(Answer::Line(password)) => password,
        Ok(_) => return 1,
        Err(e) => {
            eprintln!("checkpass: standard input: {e}");
            return 1;
        }
    };
    // Only ever the own account: there is no way to name another one.
    let name = context.caller().map_or_else(String::new, |u| u.name);
    match auth::check(context, &name, &password) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e @ Error::TooSoon(_)) => {
            eprintln!("checkpass: {e}");
            1
        }
        Err(e) => {
            eprintln!("checkpass: {}", auth::explain(e));
            1
        }
    }
}
