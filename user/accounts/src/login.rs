//! `login`: ask for name and password on a terminal and start the shell.
//!
//! `init` starts it with the terminal as standard input, output and error, in a
//! new session, without making it the controlling terminal. The shell then gets
//! the terminal for its own session. When it ends, `login` ends too and `init`
//! starts a new one.

use fe_ulib::prelude::*;
use fe_ulib::time::{Duration, Instant, SystemTime};
use fe_ulib::{Errno, env, fs, sys};
use fe_users::{Database, Session, User};
use fe_util::args;
use fe_util::config::Config;
use fe_util::datetime::DateTime;
use fe_util::tz::TimeZone;

use crate::context::{self, Context, arguments};
use crate::run::{self, Stops};
use crate::terminal::{Answer, Terminal};

const TRIES: u32 = 3;
/// Recorded as the place of the login: this program serves the console.
const PLACE: &str = "console";
const MOTD_LIMIT: u64 = 16 * 1024;

fn spec() -> args::Command {
    args::Command::new("login")
        .about("Log in on this terminal")
        .option(
            't',
            "timeout",
            "SECONDS",
            "Time to type the password, 60 if not given",
        )
        .positional("NAME", "Who to log in, asked for if not given", 0, 1)
}

fn log(context: &Context, message: &str) {
    if let Err(e) = context.db.log("login", message) {
        eprintln!("login: cannot write the log: {e}");
    }
}

/// Ask until a name and password match. `Err` holds the exit code.
fn authenticate(
    context: &Context,
    terminal: &mut Terminal,
    mut given: Option<String>,
    timeout: Duration,
) -> Result<User, i32> {
    let host = sys::hostname().unwrap_or_else(|_| "ferrite".into());
    let prompt = format!("{host} login: ");
    let mut tries = 0;
    while tries < TRIES {
        let name = match given.take() {
            Some(name) => name,
            // Waiting for somebody to sit down has no time limit.
            None => match terminal.ask(&prompt, None) {
                Ok(Answer::Line(line)) => String::from_utf8_lossy(&line).trim().to_string(),
                Ok(Answer::Interrupted) => {
                    let _ = terminal.say("\n");
                    continue;
                }
                Ok(Answer::End) => return Err(0),
                Ok(Answer::TimedOut) => return Err(1),
                Err(e) => {
                    eprintln!("login: {e}");
                    return Err(1);
                }
            },
        };
        if name.is_empty() {
            continue;
        }
        let deadline = Instant::now() + timeout;
        let password = match terminal.ask_secret("Password: ", Some(deadline)) {
            Ok(Answer::Line(password)) => password,
            Ok(Answer::TimedOut) => {
                let _ = terminal.say("Login timed out.\n");
                return Err(1);
            }
            Ok(Answer::End) => return Err(1),
            Ok(Answer::Interrupted) => continue,
            Err(e) => {
                eprintln!("login: {e}");
                return Err(1);
            }
        };
        match context.db.authenticate(&name, &password) {
            Ok(Some(user)) => return Ok(user),
            Ok(None) => {}
            Err(e) => {
                eprintln!("login: cannot check the password: {e}");
                return Err(1);
            }
        }
        tries += 1;
        // Only names of accounts are logged: what is typed here by mistake is
        // often a password.
        let known = context.db.user(&name).ok().flatten();
        let who = known.map_or_else(|| "an unknown name".into(), |u| u.name);
        log(context, &format!("FAILED LOGIN for {who} on {PLACE}"));
        fe_ulib::thread::sleep(context.delay * tries);
        let _ = terminal.say("Login incorrect\n\n");
    }
    Err(1)
}

/// The time in the time zone of the machine.
fn local_time(db: &Database, seconds: i64) -> String {
    let zone = fs::read_to_string(&db.path("/etc/ferrite.conf"))
        .ok()
        .and_then(|text| TimeZone::find(Config::parse(&text).get("timezone")?));
    let pattern = "%a %-d %b %Y %H:%M %Z";
    match zone {
        Some(zone) => zone.to_local(seconds).format(pattern),
        None => DateTime::from_unix_secs(seconds)
            .map_or_else(String::new, |t| t.format("%a %-d %b %Y %H:%M UTC")),
    }
}

/// The message of the day and when this user was last here.
fn greet(context: &Context, terminal: &mut Terminal, user: &User) {
    let motd = context.db.path("/etc/motd");
    if fs::metadata(&motd).is_ok_and(|m| m.is_file() && m.len() <= MOTD_LIMIT)
        && let Ok(text) = fs::read_to_string(&motd)
    {
        let _ = terminal.say(&text);
    }
    if let Some(last) = context.db.last_login(&user.name) {
        let when = local_time(&context.db, last.time);
        let _ = terminal.say(&format!("Last login: {when} on {}\n", last.from));
    }
    let now = SystemTime::now().unix_nanos() / 1_000_000_000;
    let noted = context.db.record_login(&user.name, PLACE);
    if let Err(e) = noted {
        eprintln!("login: cannot note the login at {now}: {e}");
    }
}

/// Start the shell and wait until it ends.
fn start(session: &Session) -> fe_ulib::Result<i32> {
    // A session of its own with this terminal.
    let mut shell = session.shell_command();
    shell.controlling_terminal(0);
    match run::run(&mut shell, Stops::Undo) {
        // The terminal already belongs to our session, so the shell stays in
        // it, as the group in the foreground.
        Err(Errno::EPERM) => {
            let mut shell = session.shell_command();
            shell.process_group(0).foreground(true);
            run::run(&mut shell, Stops::Undo)
        }
        other => other,
    }
}

/// Run `login`.
pub fn main(context: &Context, args: &[String]) -> i32 {
    let matches = match arguments(&spec(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let timeout = match matches.parsed::<u32>("timeout") {
        Ok(seconds) => Duration::from_secs(seconds.unwrap_or(60).into()),
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };
    if context.ruid != 0 || !context.privileged {
        if context::drop_privileges() {
            eprintln!("login: only the system can start a login, try su");
        }
        return 1;
    }
    let Ok(mut terminal) = Terminal::standard() else {
        eprintln!("login: standard input is not a terminal");
        return 1;
    };
    let given = matches.positional(0).map(String::from);
    let user = match authenticate(context, &mut terminal, given, timeout) {
        Ok(user) => user,
        Err(code) => return code,
    };
    let term = env::var("TERM").ok();
    let session = match context.db.session(&user, term.as_deref()) {
        Ok(session) => session,
        Err(e) => {
            eprintln!("login: {}: {e}", user.name);
            return 1;
        }
    };
    greet(context, &mut terminal, &user);
    if session.directory() == "/" && user.home != "/" {
        let _ = terminal.say(&format!("No home directory {}, starting in /\n", user.home));
    }
    log(context, &format!("{} logged in on {PLACE}", user.name));
    let code = match start(&session) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("login: {}: {e}", session.shell());
            1
        }
    };
    log(context, &format!("{} logged out", user.name));
    code
}
