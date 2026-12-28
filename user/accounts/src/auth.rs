//! Checking a password that a user of the machine types, with a limit on how
//! often that can be tried.

use fe_ulib::prelude::*;
use fe_users::Error;

use crate::context::Context;

/// Whether `password` is the one of the account `name`, asked by the user who
/// started the program.
///
/// Attempts are counted for each pair of caller and account. A count shared by
/// all accounts would be cleared by proving one's own password between guesses
/// at somebody else's.
pub fn check(context: &Context, name: &str, password: &[u8]) -> fe_users::Result<bool> {
    let throttle = context.db.throttle()?;
    let key = format!("{}.{name}", context.ruid);
    // A name that no account has cannot be a file name in every case. Those
    // share one count.
    let key = if fe_users::valid_name(name) {
        key
    } else {
        format!("{}..", context.ruid)
    };
    throttle.begin(&key)?;
    let right = context.db.authenticate(name, password)?.is_some();
    if right {
        throttle.success(&key)?;
    }
    Ok(right)
}

/// Wait after a wrong password.
pub fn pause(context: &Context) {
    fe_ulib::thread::sleep(context.delay);
}

/// The message for an error of [`check`].
pub fn explain(error: Error) -> String {
    match error {
        Error::TooSoon(_) => error.to_string(),
        other => format!("cannot check the password: {other}"),
    }
}
