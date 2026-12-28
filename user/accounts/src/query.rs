//! `whoami`, `id` and `groups`. They run without the rights of root.

use fe_ulib::prelude::*;
use fe_users::User;
use fe_util::args;

use crate::context::{Context, arguments};

/// Who is asked about: the numbers and, if there is an account, the name.
struct Subject {
    uid: u32,
    gid: u32,
    groups: Vec<u32>,
    user: Option<User>,
}

fn of_user(context: &Context, user: User) -> fe_users::Result<Subject> {
    Ok(Subject {
        uid: user.uid,
        gid: user.gid,
        groups: context.db.group_ids(&user)?,
        user: Some(user),
    })
}

/// The named user, or the caller.
fn subject(context: &Context, name: Option<&str>) -> Result<Subject, String> {
    let fail = |e| format!("cannot read the accounts: {e}");
    match name {
        Some(name) => {
            let user = context
                .db
                .user(name)
                .map_err(fail)?
                .ok_or_else(|| format!("{name}: no such user"))?;
            of_user(context, user).map_err(fail)
        }
        None => match context.db.user_by_id(context.ruid).map_err(fail)? {
            Some(user) => {
                let mut subject = of_user(context, user).map_err(fail)?;
                // The group the process really has.
                subject.groups.retain(|&g| g != context.rgid);
                subject.groups.insert(0, context.rgid);
                subject.gid = context.rgid;
                Ok(subject)
            }
            None => Ok(Subject {
                uid: context.ruid,
                gid: context.rgid,
                groups: vec![context.rgid],
                user: None,
            }),
        },
    }
}

fn group_name(context: &Context, gid: u32) -> Option<String> {
    context.db.group_by_id(gid).ok().flatten().map(|g| g.name)
}

/// The name, or the number where there is none.
fn group_label(context: &Context, gid: u32) -> String {
    group_name(context, gid).unwrap_or_else(|| gid.to_string())
}

/// Run `whoami`.
pub fn whoami(context: &Context, args: &[String]) -> i32 {
    let spec = args::Command::new("whoami").about("Print your user name");
    if let Err(code) = arguments(&spec, args) {
        return code;
    }
    match context.caller() {
        Some(user) => {
            println!("{}", user.name);
            0
        }
        None => {
            eprintln!("whoami: user number {} has no account", context.ruid);
            1
        }
    }
}

/// Run `id`.
pub fn id(context: &Context, args: &[String]) -> i32 {
    let spec = args::Command::new("id")
        .about("Print user and group numbers")
        .flag('u', "user", "Only the user number")
        .flag('g', "group", "Only the primary group number")
        .flag('G', "groups", "Only the numbers of all groups")
        .flag('n', "name", "With -u, -g or -G: names instead of numbers")
        .positional("USER", "Whom to look up, yourself by default", 0, 1);
    let matches = match arguments(&spec, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let (user, group, groups) = (
        matches.flag("user"),
        matches.flag("group"),
        matches.flag("groups"),
    );
    let chosen = [user, group, groups].iter().filter(|&&f| f).count();
    let names = matches.flag("name");
    if chosen > 1 || (names && chosen == 0) {
        eprintln!("{}", spec.error("choose one of -u, -g and -G"));
        return 2;
    }
    let subject = match subject(context, matches.positional(0)) {
        Ok(s) => s,
        Err(message) => {
            eprintln!("id: {message}");
            return 1;
        }
    };
    let user_name = subject.user.as_ref().map(|u| u.name.clone());
    let show_group = |gid: u32| {
        if names {
            group_label(context, gid)
        } else {
            gid.to_string()
        }
    };
    if user {
        match user_name {
            Some(name) if names => println!("{name}"),
            _ => println!("{}", subject.uid),
        }
    } else if group {
        println!("{}", show_group(subject.gid));
    } else if groups {
        let all: Vec<String> = subject.groups.iter().map(|&g| show_group(g)).collect();
        println!("{}", all.join(" "));
    } else {
        let named = |number: u32, name: Option<String>| match name {
            Some(name) => format!("{number}({name})"),
            None => number.to_string(),
        };
        let all: Vec<String> = subject
            .groups
            .iter()
            .map(|&g| named(g, group_name(context, g)))
            .collect();
        println!(
            "uid={} gid={} groups={}",
            named(subject.uid, user_name),
            named(subject.gid, group_name(context, subject.gid)),
            all.join(",")
        );
    }
    0
}

/// Run `groups`.
pub fn groups(context: &Context, args: &[String]) -> i32 {
    let spec = args::Command::new("groups")
        .about("Print the groups of users")
        .positional(
            "USER",
            "Whom to look up, yourself by default",
            0,
            usize::MAX,
        );
    let matches = match arguments(&spec, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let asked: Vec<Option<&str>> = if matches.positionals().is_empty() {
        vec![None]
    } else {
        matches
            .positionals()
            .iter()
            .map(|n| Some(n.as_str()))
            .collect()
    };
    let mut code = 0;
    for name in asked {
        match subject(context, name) {
            Ok(subject) => {
                let all: Vec<String> = subject
                    .groups
                    .iter()
                    .map(|&g| group_label(context, g))
                    .collect();
                match name {
                    Some(name) => println!("{name} : {}", all.join(" ")),
                    None => println!("{}", all.join(" ")),
                }
            }
            Err(message) => {
                eprintln!("groups: {message}");
                code = 1;
            }
        }
    }
    code
}
