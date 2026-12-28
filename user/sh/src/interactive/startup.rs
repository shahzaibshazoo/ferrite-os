//! Login and interactive startup file loading (`/etc/profile`, `~/.profile`,
//! `~/.shrc`, and `$ENV`).

use fe_ulib::prelude::*;
use fe_ulib::{Errno, fs, path};

use crate::shell::{Exec, Flow, Opt, Shell};

/// Source startup files (`/etc/profile`, `~/.profile`, `~/.shrc`, or `$ENV`)
/// according to the shell's login and interactive flags.
pub fn load_startup_files(shell: &mut Shell) -> Exec<()> {
    if shell.option(Opt::Login) {
        source_if_present(shell, "/etc/profile")?;
        let profile = path::join(&shell.home(), ".profile");
        source_if_present(shell, &profile)?;
    }

    if shell.interactive() {
        let rc_path = match shell.vars.value("ENV").filter(|s| !s.is_empty()) {
            Some(env_path) => expand_leading_tilde(shell, env_path),
            None => path::join(&shell.home(), ".shrc"),
        };
        source_if_present(shell, &rc_path)?;
    }

    Ok(())
}

fn expand_leading_tilde(shell: &Shell, raw: &str) -> String {
    if raw == "~" {
        return shell.home();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return path::join(&shell.home(), rest);
    }
    raw.into()
}

fn source_if_present(shell: &mut Shell, file_path: &str) -> Exec<()> {
    match fs::metadata(file_path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) | Err(Errno::ENOENT) | Err(Errno::ENOTDIR) => return Ok(()),
        Err(e) => {
            shell.error(&format!("{file_path}: {e}"));
            return Ok(());
        }
    }

    let source = match fs::read_to_string(file_path) {
        Ok(text) => text,
        Err(Errno::ENOENT) => return Ok(()),
        Err(e) => {
            shell.error(&format!("{file_path}: {e}"));
            return Ok(());
        }
    };

    match shell.run_source(&source, Some(file_path)) {
        Ok(_) => Ok(()),
        Err(Flow::Exit(code)) => Err(Flow::Exit(code)),
        Err(Flow::Abort(_))
        | Err(Flow::Interrupt)
        | Err(Flow::Return(_))
        | Err(Flow::Break(_))
        | Err(Flow::Continue(_)) => Ok(()),
    }
}
