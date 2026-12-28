//! `useradd`, `userdel` and `usermod`. Only root may use them.

use fe_ulib::prelude::*;
use fe_users::{HomeStatus, NewUser, Removal, UserChange};
use fe_util::args;

use crate::context::{self, Context, arguments};
use crate::terminal::{self, Answer, read_line};

/// Refuse everybody but root. The rights of the file are given up first, so
/// that nothing later in the program can use them.
fn only_root(context: &Context, program: &str) -> bool {
    if context.ruid == 0 && context.privileged {
        return true;
    }
    if context::drop_privileges() {
        if context.ruid != 0 {
            eprintln!("{program}: only root may do this, try sudo {program}");
        } else {
            eprintln!("{program}: must be owned by root and have the set-user-id bit");
        }
    }
    false
}

fn log(context: &Context, program: &str, message: &str) {
    if let Err(e) = context.db.log(program, message) {
        eprintln!("{program}: cannot write the log: {e}");
    }
}

fn names(list: Option<&str>) -> Vec<&str> {
    list.map_or_else(Vec::new, |l| {
        l.split(',').filter(|n| !n.is_empty()).collect()
    })
}

fn useradd_spec() -> args::Command {
    args::Command::new("useradd")
        .about("Add a user")
        .option('c', "comment", "NAME", "The full name")
        .option('s', "shell", "PATH", "The login shell")
        .option('G', "groups", "LIST", "Further groups, separated by commas")
        .option('u', "uid", "NUMBER", "User number")
        .flag('a', "admin", "Let the user run sudo")
        .flag('M', "no-create-home", "Do not make a home directory")
        .flag(
            None,
            "password-stdin",
            "Read the password from standard input",
        )
        .positional("NAME", "The login name", 1, 1)
}

/// Run `useradd`.
pub fn useradd(context: &Context, args: &[String]) -> i32 {
    let matches = match arguments(&useradd_spec(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let uid = match matches.parsed::<u32>("uid") {
        Ok(uid) => uid,
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };
    if !only_root(context, "useradd") {
        return 1;
    }
    let name = matches.positional(0).unwrap_or_default();
    let password = if matches.flag("password-stdin") {
        match terminal::stdin().and_then(|f| read_line(&f, None)) {
            Ok(Answer::Line(line)) => Some(line),
            _ => {
                eprintln!("useradd: no password on standard input");
                return 1;
            }
        }
    } else {
        None
    };
    let groups = names(matches.value("groups"));
    let mut new = NewUser::new(name);
    new.full_name = matches.value("comment").unwrap_or("");
    if let Some(shell) = matches.value("shell") {
        new.shell = shell;
    }
    new.uid = uid;
    new.password = password.as_ref().map(|p| p.as_slice());
    new.admin = matches.flag("admin");
    new.groups = &groups;
    new.create_home = !matches.flag("no-create-home");
    match context.db.add_user(&new) {
        Ok(added) => {
            let user = added.user;
            log(
                context,
                "useradd",
                &format!("added {name} with number {}", user.uid),
            );
            if added.home == Some(HomeStatus::Existed) {
                eprintln!(
                    "useradd: {}: already existed, ownership and 0700 mode repaired while keeping existing files",
                    context.db.path(&user.home)
                );
            }
            if new.password.is_none() {
                println!("Set a password with: passwd {name}");
            }
            0
        }
        Err(e) => {
            eprintln!("useradd: {name}: {e}");
            1
        }
    }
}

fn userdel_spec() -> args::Command {
    args::Command::new("userdel")
        .about("Remove a user")
        .flag('r', "remove", "Delete the home directory too")
        .flag(
            'f',
            "force",
            "Even as the last administrator (or with programs running without -r)",
        )
        .positional("NAME", "The login name", 1, 1)
}

/// Run `userdel`.
pub fn userdel(context: &Context, args: &[String]) -> i32 {
    let matches = match arguments(&userdel_spec(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if !only_root(context, "userdel") {
        return 1;
    }
    let name = matches.positional(0).unwrap_or_default();
    let how = Removal {
        home: matches.flag("remove"),
        force: matches.flag("force"),
    };
    match context.db.remove_user(name, how) {
        Ok(_) => {
            log(context, "userdel", &format!("removed {name}"));
            0
        }
        Err(e) => {
            eprintln!("userdel: {name}: {e}");
            1
        }
    }
}

fn usermod_spec() -> args::Command {
    args::Command::new("usermod")
        .about("Change a user")
        .option('c', "comment", "NAME", "A new full name")
        .option('s', "shell", "PATH", "A new login shell")
        .option('G', "groups", "LIST", "The groups besides the primary one")
        .flag(
            'a',
            "append",
            "With -G: add these groups and keep the others",
        )
        .option(None, "remove-groups", "LIST", "Leave these groups")
        .flag('L', "lock", "Stop the password from working")
        .flag('U', "unlock", "Let a locked password work again")
        .positional("NAME", "The login name", 1, 1)
}

/// Run `usermod`.
pub fn usermod(context: &Context, args: &[String]) -> i32 {
    let matches = match arguments(&usermod_spec(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let (append, lock, unlock) = (
        matches.flag("append"),
        matches.flag("lock"),
        matches.flag("unlock"),
    );
    let usage = |message| {
        eprintln!("{}", usermod_spec().error(message));
        2
    };
    if lock && unlock {
        return usage("-L and -U exclude each other");
    }
    if append && matches.value("groups").is_none() {
        return usage("-a needs -G");
    }
    if !only_root(context, "usermod") {
        return 1;
    }
    let name = matches.positional(0).unwrap_or_default();
    let listed = matches.value("groups").map(|l| names(Some(l)));
    let leave = names(matches.value("remove-groups"));
    let mut change = UserChange {
        full_name: matches.value("comment"),
        shell: matches.value("shell"),
        remove_groups: &leave,
        ..UserChange::default()
    };
    if let Some(list) = &listed {
        if append {
            change.add_groups = list;
        } else {
            change.set_groups = Some(list);
        }
    }
    let result = context.db.update_user(name, &change).and_then(|()| {
        if lock {
            context.db.lock_password(name)
        } else if unlock {
            context.db.unlock_password(name)
        } else {
            Ok(())
        }
    });
    match result {
        Ok(()) => {
            log(context, "usermod", &format!("changed {name}"));
            0
        }
        Err(e) => {
            eprintln!("usermod: {name}: {e}");
            1
        }
    }
}
