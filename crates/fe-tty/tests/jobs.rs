//! Sessions, the foreground group and background processes.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::process::{SIGTTIN, SIGTTOU};
use fe_tty::{Access, Caller, Pty, Signal, TOSTOP};

const SESSION: i32 = 4;
const FRONT: i32 = 4;
const BACK: i32 = 8;

fn caller(group: i32) -> Caller {
    Caller {
        session: SESSION,
        group,
        ..Caller::default()
    }
}

fn stop(signo: i32) -> Access {
    Access::Stop(Signal { group: BACK, signo })
}

#[test]
fn a_terminal_belongs_to_one_session() {
    let mut t = tty();
    assert_eq!((t.session(), t.foreground()), (0, 0));
    assert_eq!(t.acquire(0, 0), Err(Errno::EPERM));
    t.acquire(SESSION, FRONT).unwrap();
    assert_eq!((t.session(), t.foreground()), (SESSION, FRONT));
    assert_eq!(t.acquire(99, 99), Err(Errno::EPERM));
    t.set_foreground(BACK);
    assert_eq!(t.foreground(), BACK);
    t.release(99);
    assert_eq!(t.session(), SESSION);
    t.release(SESSION);
    assert_eq!((t.session(), t.foreground()), (0, 0));
    t.acquire(99, 99).unwrap();
}

#[test]
fn a_background_read_stops_the_reader() {
    let mut t = tty();
    t.acquire(SESSION, FRONT).unwrap();
    assert_eq!(t.check_read(&caller(FRONT)), Access::Allowed);
    assert_eq!(t.check_read(&caller(BACK)), stop(SIGTTIN));
    let ignoring = Caller {
        ignores_ttin: true,
        ..caller(BACK)
    };
    assert_eq!(t.check_read(&ignoring), Access::Refused(Errno::EIO));
    let orphan = Caller {
        orphaned: true,
        ..caller(BACK)
    };
    assert_eq!(t.check_read(&orphan), Access::Refused(Errno::EIO));
}

#[test]
fn a_background_write_is_allowed_unless_tostop_is_set() {
    let mut t = tty();
    t.acquire(SESSION, FRONT).unwrap();
    assert_eq!(t.check_write(&caller(BACK)), Access::Allowed);
    let mut modes = t.termios();
    modes.lflag |= TOSTOP;
    let _ = t.set_termios(modes);
    assert_eq!(t.check_write(&caller(BACK)), stop(SIGTTOU));
    assert_eq!(t.check_write(&caller(FRONT)), Access::Allowed);
    let ignoring = Caller {
        ignores_ttou: true,
        ..caller(BACK)
    };
    assert_eq!(t.check_write(&ignoring), Access::Allowed);
}

#[test]
fn a_background_change_of_the_terminal_stops_the_process() {
    let mut t = tty();
    t.acquire(SESSION, FRONT).unwrap();
    assert_eq!(t.check_change(&caller(BACK)), stop(SIGTTOU));
    assert_eq!(t.check_change(&caller(FRONT)), Access::Allowed);
    // A shell takes the terminal back while ignoring SIGTTOU.
    let shell = Caller {
        ignores_ttou: true,
        ..caller(BACK)
    };
    assert_eq!(t.check_change(&shell), Access::Allowed);
    let orphan = Caller {
        orphaned: true,
        ..caller(BACK)
    };
    assert_eq!(t.check_change(&orphan), Access::Refused(Errno::EIO));
}

#[test]
fn other_sessions_and_free_terminals_are_not_restricted() {
    let mut t = tty();
    let stranger = Caller {
        session: 50,
        group: 51,
        ..Caller::default()
    };
    for who in [stranger, caller(BACK)] {
        assert_eq!(t.check_read(&who), Access::Allowed);
        assert_eq!(t.check_change(&who), Access::Allowed);
    }
    t.acquire(SESSION, FRONT).unwrap();
    assert_eq!(t.check_read(&stranger), Access::Allowed);
    assert_eq!(t.check_change(&stranger), Access::Allowed);
}

#[test]
fn a_hung_up_pty_restricts_nobody() {
    let mut p = Pty::new().unwrap();
    p.open_terminal().unwrap();
    p.acquire(SESSION, FRONT).unwrap();
    assert_eq!(p.check_read(&caller(BACK)), stop(SIGTTIN));
    assert_eq!(p.check_change(&caller(BACK)), stop(SIGTTOU));
    assert_eq!(p.check_write(&caller(BACK)), Access::Allowed);
    assert_eq!(p.foreground(), FRONT);
    let _ = p.close_master();
    assert_eq!(p.check_read(&caller(BACK)), Access::Allowed);
    assert_eq!(p.check_change(&caller(BACK)), Access::Allowed);
    p.release(SESSION);
    assert_eq!(p.foreground(), 0);
}
