//! `cargo xtask update`: remote SFTP + sudo `/boot` update with rollback backup.
//!
//! Owned by Track 15 after `iface-xtask`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};

use fe_util::args::Command;

use crate::config::{XtaskError, valid_username};
use crate::paths::{
    KERNEL_IMAGE_NAME, KERNEL_IMAGE_PREV_NAME, SYSTEM_IMAGE_NAME, SYSTEM_IMAGE_PREV_NAME,
    TARGET_BOOT_DIR, WorkspacePaths,
};

/// Default SSH port for remote updates.
pub const DEFAULT_UPDATE_PORT: u16 = 22;

/// Prefix of private remote staging directories created with `mktemp -d`.
const REMOTE_STAGE_PREFIX: &str = "/tmp/ferrite-update.";

/// Template passed to remote `mktemp -d`.
const REMOTE_STAGE_TEMPLATE: &str = "/tmp/ferrite-update.XXXXXX";

/// Parsed options for `cargo xtask update`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateOptions {
    /// Non-root SSH account name on the target machine.
    pub user: String,
    /// Hostname or IP address of the target Ferrite board.
    pub host: String,
    /// SSH TCP port (default 22).
    pub port: u16,
    /// Optional SSH private key path.
    pub identity: Option<PathBuf>,
    /// Local `kernel8.img` to upload.
    pub kernel: PathBuf,
    /// Local `system.img` to upload.
    pub system: PathBuf,
    /// Install images without rebooting the remote machine.
    pub no_reboot: bool,
}

/// Command line specification for `xtask update`.
pub fn command() -> Command {
    Command::new("xtask update")
        .about("Upload kernel8.img and system.img over SSH, install to /boot and reboot")
        .option('p', "port", "PORT", "SSH port on the target (default 22)")
        .option('i', "identity", "FILE", "SSH private key file")
        .option(
            None,
            "kernel",
            "FILE",
            "Kernel image path (default kernel8.img)",
        )
        .option(
            None,
            "system",
            "FILE",
            "System image path (default system.img)",
        )
        .flag(
            None,
            "no-reboot",
            "Install new boot files without rebooting",
        )
        .positional("USER@HOST", "Remote administrator account and host", 1, 1)
}

/// Parses arguments for `xtask update`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<UpdateOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;
    let target = matches
        .positional(0)
        .ok_or_else(|| cmd.error("missing USER@HOST target"))?;
    let Some((user, host)) = target.split_once('@') else {
        return Err(cmd.error("target must be in USER@HOST form").into());
    };
    if user == "root" {
        return Err(cmd
            .error("root SSH login is disabled, specify an administrator user")
            .into());
    }
    if !valid_username(user) {
        return Err(cmd.error("invalid SSH username").into());
    }
    if host.is_empty()
        || host.contains('@')
        || host.starts_with('-')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(cmd.error("invalid target host").into());
    }

    let port: u16 = matches.parsed("port")?.unwrap_or(DEFAULT_UPDATE_PORT);
    if port == 0 {
        return Err(cmd.error("--port must be between 1 and 65535").into());
    }

    Ok(UpdateOptions {
        user: user.to_string(),
        host: host.to_string(),
        port,
        identity: matches.value("identity").map(PathBuf::from),
        kernel: matches
            .value("kernel")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.kernel_image()),
        system: matches
            .value("system")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.system_image()),
        no_reboot: matches.flag("no-reboot"),
    })
}

/// Executes `xtask update`.
pub fn execute(_paths: &WorkspacePaths, opts: &UpdateOptions) -> Result<(), XtaskError> {
    let (kernel_size, system_size) = validate_local_inputs(opts)?;
    let kernel_sha = sha256_file(&opts.kernel)?;
    let system_sha = sha256_file(&opts.system)?;

    println!(
        "update: kernel {} ({} bytes, sha256 {})",
        opts.kernel.display(),
        kernel_size,
        &kernel_sha[..16]
    );
    println!(
        "update: system {} ({} bytes, sha256 {})",
        opts.system.display(),
        system_size,
        &system_sha[..16]
    );

    let stage_dir_raw = run_ssh_capture(opts, &build_mktemp_remote_command())?;
    let stage_dir = validate_remote_stage_dir(&stage_dir_raw)?;

    println!(
        "update: uploading images to {}@{}:{} over sftp (port {})",
        opts.user, opts.host, stage_dir, opts.port
    );
    if let Err(err) = run_sftp_upload(opts, &stage_dir) {
        cleanup_remote_stage(opts, &stage_dir);
        return Err(err);
    }

    println!("update: verifying SHA-256 digests on {}", opts.host);
    let verify_cmd = build_verify_remote_command(&stage_dir)?;
    let verify_out = match run_ssh_capture(opts, &verify_cmd) {
        Ok(out) => out,
        Err(err) => {
            cleanup_remote_stage(opts, &stage_dir);
            return Err(err);
        }
    };
    if let Err(err) = verify_remote_digests(&verify_out, &stage_dir, &kernel_sha, &system_sha) {
        cleanup_remote_stage(opts, &stage_dir);
        return Err(err);
    }

    println!(
        "update: installing to {} via sudo (keeping .prev backups)",
        TARGET_BOOT_DIR
    );
    if let Err(err) = run_remote_install(opts, &stage_dir, &kernel_sha, &system_sha) {
        cleanup_remote_stage(opts, &stage_dir);
        return Err(err);
    }

    if opts.no_reboot {
        println!(
            "update: installed on {} without reboot (--no-reboot)",
            opts.host
        );
    } else {
        println!("update: triggering reboot on {}", opts.host);
        run_remote_reboot(opts)?;
        println!("update: installed and reboot triggered on {}", opts.host);
    }
    Ok(())
}

/// Parses arguments and runs `xtask update`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}

fn update_err(reason: impl Into<String>) -> XtaskError {
    XtaskError::Message {
        subject: "update".to_string(),
        reason: reason.into(),
    }
}

fn validate_local_inputs(opts: &UpdateOptions) -> Result<(u64, u64), XtaskError> {
    let kernel_size = check_non_empty_file(&opts.kernel, KERNEL_IMAGE_NAME)?;
    let system_size = check_non_empty_file(&opts.system, SYSTEM_IMAGE_NAME)?;
    if let Some(identity) = &opts.identity {
        let meta = fs::metadata(identity).map_err(|err| {
            update_err(format!(
                "SSH identity file {} is unreadable: {err}",
                identity.display()
            ))
        })?;
        if !meta.is_file() {
            return Err(update_err(format!(
                "SSH identity path {} is not a regular file",
                identity.display()
            )));
        }
    }
    Ok((kernel_size, system_size))
}

fn check_non_empty_file(path: &Path, label: &str) -> Result<u64, XtaskError> {
    let meta = fs::metadata(path).map_err(|err| {
        update_err(format!(
            "{label} at {} is missing or unreadable: {err} (run `cargo xtask build` first)",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(update_err(format!(
            "{label} at {} is not a regular file",
            path.display()
        )));
    }
    if meta.len() == 0 {
        return Err(update_err(format!(
            "{label} at {} is empty",
            path.display()
        )));
    }
    Ok(meta.len())
}

fn sha256_file(path: &Path) -> Result<String, XtaskError> {
    let output = ProcessCommand::new("sha256sum")
        .arg("--")
        .arg(path)
        .output()
        .map_err(|err| XtaskError::io("running host sha256sum", err))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(update_err(format!(
            "sha256sum failed on {}: {}",
            path.display(),
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let digest = stdout
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !is_valid_sha256(&digest) {
        return Err(update_err(format!(
            "unexpected sha256sum output for {}: {}",
            path.display(),
            stdout.trim()
        )));
    }
    Ok(digest)
}

fn is_valid_sha256(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_remote_stage_dir(raw: &str) -> Result<String, XtaskError> {
    let trimmed = raw.trim();
    let Some(suffix) = trimmed.strip_prefix(REMOTE_STAGE_PREFIX) else {
        return Err(update_err(format!(
            "unexpected remote staging directory from mktemp: {trimmed}"
        )));
    };
    if suffix.is_empty()
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(update_err(format!(
            "unsafe remote staging directory name from mktemp: {trimmed}"
        )));
    }
    Ok(trimmed.to_string())
}

fn stage_paths(stage_dir: &str) -> Result<(String, String), XtaskError> {
    let dir = validate_remote_stage_dir(stage_dir)?;
    Ok((
        format!("{dir}/{KERNEL_IMAGE_NAME}"),
        format!("{dir}/{SYSTEM_IMAGE_NAME}"),
    ))
}

fn destination(opts: &UpdateOptions) -> String {
    format!("{}@{}", opts.user, opts.host)
}

fn build_sftp_args(opts: &UpdateOptions) -> Vec<String> {
    let mut args = vec![
        "-b".to_string(),
        "-".to_string(),
        "-P".to_string(),
        opts.port.to_string(),
    ];
    if let Some(identity) = &opts.identity {
        args.push("-i".to_string());
        args.push(identity.to_string_lossy().into_owned());
    }
    args.push("--".to_string());
    args.push(destination(opts));
    args
}

fn build_sftp_batch(kernel: &Path, system: &Path, stage_dir: &str) -> Result<String, XtaskError> {
    let (stage_kernel, stage_system) = stage_paths(stage_dir)?;
    let k = format_sftp_local_path(kernel)?;
    let s = format_sftp_local_path(system)?;
    Ok(format!("put {k} {stage_kernel}\nput {s} {stage_system}\n"))
}

fn format_sftp_local_path(path: &Path) -> Result<String, XtaskError> {
    let raw = path.to_str().ok_or_else(|| {
        update_err(format!(
            "local image path {} is not valid UTF-8",
            path.display()
        ))
    })?;
    if raw.is_empty() {
        return Err(update_err("local image path cannot be empty"));
    }
    if raw.chars().any(char::is_control) {
        return Err(update_err(format!(
            "local image path {} contains control characters unsupported by sftp batch mode",
            path.display()
        )));
    }
    if raw
        .chars()
        .any(|c| matches!(c, '"' | '\'' | '\\' | '*' | '?' | '['))
    {
        return Err(update_err(format!(
            "local image path {} contains quote, escape or glob characters unsupported by sftp batch mode",
            path.display()
        )));
    }
    let normalized = if raw.starts_with('-') {
        format!("./{raw}")
    } else {
        raw.to_string()
    };
    if normalized.chars().any(char::is_whitespace) {
        Ok(format!("\"{normalized}\""))
    } else {
        Ok(normalized)
    }
}

fn build_ssh_base_args(opts: &UpdateOptions, allocate_tty: bool) -> Vec<String> {
    let mut args = Vec::new();
    if allocate_tty {
        args.push("-t".to_string());
    }
    args.push("-p".to_string());
    args.push(opts.port.to_string());
    if let Some(identity) = &opts.identity {
        args.push("-i".to_string());
        args.push(identity.to_string_lossy().into_owned());
    }
    args.push("--".to_string());
    args.push(destination(opts));
    args
}

fn build_mktemp_remote_command() -> String {
    format!("mktemp -d {REMOTE_STAGE_TEMPLATE}")
}

fn build_verify_remote_command(stage_dir: &str) -> Result<String, XtaskError> {
    let (stage_kernel, stage_system) = stage_paths(stage_dir)?;
    Ok(format!("sha256sum {stage_kernel} {stage_system}"))
}

fn build_cleanup_remote_command(stage_dir: &str) -> Result<String, XtaskError> {
    let dir = validate_remote_stage_dir(stage_dir)?;
    Ok(format!("rm -rf -- {dir}"))
}

fn build_install_shell_body(
    boot_dir: &str,
    stage_dir: &str,
    expected_kernel_sha: &str,
    expected_system_sha: &str,
) -> Result<String, XtaskError> {
    let dir = validate_remote_stage_dir(stage_dir)?;
    let kernel_sha = expected_kernel_sha.to_ascii_lowercase();
    let system_sha = expected_system_sha.to_ascii_lowercase();
    if !is_valid_sha256(&kernel_sha) || !is_valid_sha256(&system_sha) {
        return Err(update_err(
            "expected 64-hex SHA-256 digests before remote install",
        ));
    }

    let stage_kernel = format!("{dir}/{KERNEL_IMAGE_NAME}");
    let stage_system = format!("{dir}/{SYSTEM_IMAGE_NAME}");
    let boot_kernel = format!("{boot_dir}/{KERNEL_IMAGE_NAME}");
    let boot_kernel_new = format!("{boot_kernel}.new");
    let boot_kernel_prev = format!("{boot_dir}/{KERNEL_IMAGE_PREV_NAME}");
    let boot_system = format!("{boot_dir}/{SYSTEM_IMAGE_NAME}");
    let boot_system_new = format!("{boot_system}.new");
    let boot_system_prev = format!("{boot_dir}/{SYSTEM_IMAGE_PREV_NAME}");

    Ok(format!(
        "set -e; \
         [ -d {dir} ] && [ ! -L {dir} ]; \
         [ -f {stage_kernel} ] && [ ! -L {stage_kernel} ]; \
         [ -f {stage_system} ] && [ ! -L {stage_system} ]; \
         set -- $(sha256sum {stage_kernel}); [ \"$1\" = \"{kernel_sha}\" ]; \
         set -- $(sha256sum {stage_system}); [ \"$1\" = \"{system_sha}\" ]; \
         if [ -f {boot_kernel} ]; then cp {boot_kernel} {boot_kernel_prev}; fi; \
         if [ -f {boot_system} ]; then cp {boot_system} {boot_system_prev}; fi; \
         cp {stage_kernel} {boot_kernel_new}; \
         cp {stage_system} {boot_system_new}; \
         sync || true; \
         mv {boot_kernel_new} {boot_kernel}; \
         mv {boot_system_new} {boot_system}; \
         sync || true; \
         rm -rf -- {dir}"
    ))
}

fn build_install_remote_command(
    stage_dir: &str,
    expected_kernel_sha: &str,
    expected_system_sha: &str,
) -> Result<String, XtaskError> {
    let script = build_install_shell_body(
        TARGET_BOOT_DIR,
        stage_dir,
        expected_kernel_sha,
        expected_system_sha,
    )?;
    Ok(format!("sudo sh -c '{script}'"))
}

fn build_reboot_remote_command() -> &'static str {
    "sudo reboot"
}

fn parse_sha256sum_output(stdout: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        let path = rest.trim_start().trim_start_matches('*');
        let lower = hash.to_ascii_lowercase();
        if is_valid_sha256(&lower) && !path.is_empty() {
            map.insert(path.to_string(), lower);
        }
    }
    map
}

fn verify_remote_digests(
    stdout: &str,
    stage_dir: &str,
    expected_kernel: &str,
    expected_system: &str,
) -> Result<(), XtaskError> {
    let (stage_kernel, stage_system) = stage_paths(stage_dir)?;
    let parsed = parse_sha256sum_output(stdout);

    let remote_kernel = parsed.get(&stage_kernel).ok_or_else(|| {
        update_err(format!(
            "remote sha256sum output did not include {stage_kernel}"
        ))
    })?;
    if remote_kernel != expected_kernel {
        return Err(update_err(format!(
            "SHA-256 mismatch for {KERNEL_IMAGE_NAME}: local {expected_kernel}, remote {remote_kernel}"
        )));
    }

    let remote_system = parsed.get(&stage_system).ok_or_else(|| {
        update_err(format!(
            "remote sha256sum output did not include {stage_system}"
        ))
    })?;
    if remote_system != expected_system {
        return Err(update_err(format!(
            "SHA-256 mismatch for {SYSTEM_IMAGE_NAME}: local {expected_system}, remote {remote_system}"
        )));
    }

    Ok(())
}

fn interpret_install_status(exit_code: Option<i32>) -> Result<(), XtaskError> {
    if exit_code == Some(0) {
        return Ok(());
    }
    let code_str = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".to_string());
    Err(update_err(format!(
        "remote sudo install failed with exit status {code_str}"
    )))
}

fn interpret_reboot_status(exit_code: Option<i32>) -> Result<(), XtaskError> {
    // OpenSSH exits 255 when reboot closes the remote connection immediately.
    if exit_code == Some(0) || exit_code == Some(255) {
        return Ok(());
    }
    let code_str = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".to_string());
    Err(update_err(format!(
        "remote sudo reboot failed with exit status {code_str}"
    )))
}

fn cleanup_remote_stage(opts: &UpdateOptions, stage_dir: &str) {
    if let Ok(cmd) = build_cleanup_remote_command(stage_dir) {
        let _ = run_ssh_capture(opts, &cmd);
    }
}

fn run_sftp_upload(opts: &UpdateOptions, stage_dir: &str) -> Result<(), XtaskError> {
    let batch = build_sftp_batch(&opts.kernel, &opts.system, stage_dir)?;
    let args = build_sftp_args(opts);
    let mut child = ProcessCommand::new("sftp")
        .args(&args)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|err| XtaskError::io("spawning sftp", err))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(batch.as_bytes())
            .map_err(|err| XtaskError::io("writing sftp batch commands", err))?;
    }

    let status = child
        .wait()
        .map_err(|err| XtaskError::io("waiting for sftp", err))?;
    if !status.success() {
        return Err(update_err(format!(
            "sftp upload to {}@{} failed with status {status}",
            opts.user, opts.host
        )));
    }
    Ok(())
}

fn run_ssh_capture(opts: &UpdateOptions, remote_cmd: &str) -> Result<String, XtaskError> {
    let mut args = build_ssh_base_args(opts, false);
    args.push(remote_cmd.to_string());
    let output = ProcessCommand::new("ssh")
        .args(&args)
        .output()
        .map_err(|err| XtaskError::io("running ssh", err))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(update_err(format!(
            "ssh command on {} failed ({}): {}",
            opts.host,
            output.status,
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn run_remote_install(
    opts: &UpdateOptions,
    stage_dir: &str,
    kernel_sha: &str,
    system_sha: &str,
) -> Result<(), XtaskError> {
    let mut args = build_ssh_base_args(opts, true);
    args.push(build_install_remote_command(
        stage_dir, kernel_sha, system_sha,
    )?);
    let status = ProcessCommand::new("ssh")
        .args(&args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|err| XtaskError::io("running ssh sudo install", err))?;
    interpret_install_status(status.code())
}

fn run_remote_reboot(opts: &UpdateOptions) -> Result<(), XtaskError> {
    let mut args = build_ssh_base_args(opts, true);
    args.push(build_reboot_remote_command().to_string());
    let status = ProcessCommand::new("ssh")
        .args(&args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|err| XtaskError::io("running ssh sudo reboot", err))?;
    interpret_reboot_status(status.code())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "ferrite-update-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn sha256_file_and_remote_digest_verification_match_and_catch_corruption() {
        let tmp = TempDir::new("sha256");
        let kernel = tmp.path.join("kernel8.img");
        let system = tmp.path.join("system.img");
        fs::write(&kernel, b"ferrite-kernel-bytes").unwrap();
        fs::write(&system, b"ferrite-system-bytes").unwrap();

        let k_sha = sha256_file(&kernel).unwrap();
        let s_sha = sha256_file(&system).unwrap();
        assert_eq!(k_sha.len(), 64);
        assert_eq!(s_sha.len(), 64);
        assert_ne!(k_sha, s_sha);

        let stage_dir = "/tmp/ferrite-update.Ab12Cd";
        let stage_k = format!("{stage_dir}/kernel8.img");
        let stage_s = format!("{stage_dir}/system.img");

        let good_stdout = format!("{k_sha}  {stage_k}\n{s_sha}  {stage_s}\n");
        verify_remote_digests(&good_stdout, stage_dir, &k_sha, &s_sha).unwrap();

        let bad_hash = "0".repeat(64);
        let bad_stdout = format!("{k_sha}  {stage_k}\n{bad_hash}  {stage_s}\n");
        let err = verify_remote_digests(&bad_stdout, stage_dir, &k_sha, &s_sha).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");

        let missing_stdout = format!("{k_sha}  {stage_k}\n");
        let err = verify_remote_digests(&missing_stdout, stage_dir, &k_sha, &s_sha).unwrap_err();
        assert!(err.to_string().contains(&stage_s), "{err}");
    }

    #[test]
    fn remote_commands_use_private_mktemp_dir_in_sudo_sha256_atomic_mv_and_separate_reboot() {
        let opts = UpdateOptions {
            user: "adminuser".to_string(),
            host: "ferrite-pi.local".to_string(),
            port: 2222,
            identity: Some(PathBuf::from("/tmp/id_ed25519")),
            kernel: PathBuf::from("/tmp/out/kernel8.img"),
            system: PathBuf::from("/tmp/out/system.img"),
            no_reboot: false,
        };

        assert_eq!(
            build_mktemp_remote_command(),
            "mktemp -d /tmp/ferrite-update.XXXXXX"
        );
        let stage_dir = validate_remote_stage_dir("/tmp/ferrite-update.Xy98Zq\n").unwrap();
        assert_eq!(stage_dir, "/tmp/ferrite-update.Xy98Zq");

        for unsafe_dir in [
            "/tmp/other-dir",
            "/tmp/ferrite-update.",
            "/tmp/ferrite-update.a/b",
            "/tmp/ferrite-update.a;rm -rf /",
            "/tmp/ferrite-update.a'b",
            "/tmp/ferrite-update.a b",
        ] {
            assert!(
                validate_remote_stage_dir(unsafe_dir).is_err(),
                "should reject unsafe stage dir: {unsafe_dir}"
            );
        }

        let sftp_args = build_sftp_args(&opts);
        assert_eq!(
            sftp_args,
            vec![
                "-b",
                "-",
                "-P",
                "2222",
                "-i",
                "/tmp/id_ed25519",
                "--",
                "adminuser@ferrite-pi.local"
            ]
        );

        let batch = build_sftp_batch(&opts.kernel, &opts.system, &stage_dir).unwrap();
        assert_eq!(
            batch,
            "put /tmp/out/kernel8.img /tmp/ferrite-update.Xy98Zq/kernel8.img\n\
             put /tmp/out/system.img /tmp/ferrite-update.Xy98Zq/system.img\n"
        );

        let verify_cmd = build_verify_remote_command(&stage_dir).unwrap();
        assert_eq!(
            verify_cmd,
            "sha256sum /tmp/ferrite-update.Xy98Zq/kernel8.img /tmp/ferrite-update.Xy98Zq/system.img"
        );

        let k_sha = "a".repeat(64);
        let s_sha = "b".repeat(64);
        let install_cmd = build_install_remote_command(&stage_dir, &k_sha, &s_sha).unwrap();
        assert!(install_cmd.starts_with("sudo sh -c '"), "{install_cmd}");
        assert!(install_cmd.contains(&k_sha), "{install_cmd}");
        assert!(install_cmd.contains(&s_sha), "{install_cmd}");
        assert!(
            install_cmd.contains("[ ! -L /tmp/ferrite-update.Xy98Zq/kernel8.img ]"),
            "{install_cmd}"
        );
        assert!(
            install_cmd.contains("cp /boot/kernel8.img /boot/kernel8.img.prev"),
            "{install_cmd}"
        );
        assert!(
            install_cmd.contains("cp /boot/system.img /boot/system.img.prev"),
            "{install_cmd}"
        );
        assert!(
            install_cmd.contains("cp /tmp/ferrite-update.Xy98Zq/kernel8.img /boot/kernel8.img.new"),
            "{install_cmd}"
        );
        assert!(
            install_cmd.contains("cp /tmp/ferrite-update.Xy98Zq/system.img /boot/system.img.new"),
            "{install_cmd}"
        );
        assert!(
            install_cmd.contains("mv /boot/kernel8.img.new /boot/kernel8.img"),
            "{install_cmd}"
        );
        assert!(
            install_cmd.contains("mv /boot/system.img.new /boot/system.img"),
            "{install_cmd}"
        );
        assert!(
            install_cmd.contains("rm -rf -- /tmp/ferrite-update.Xy98Zq"),
            "{install_cmd}"
        );
        assert!(
            !install_cmd.contains("reboot"),
            "install step must not reboot before confirming exit 0: {install_cmd}"
        );

        // Verify ordering: sha256 check happens before touching /boot, sync before mv.
        let sha_pos = install_cmd.find("sha256sum").unwrap();
        let prev_pos = install_cmd.find(".prev").unwrap();
        let new_pos = install_cmd.find("/boot/kernel8.img.new").unwrap();
        let sync_pos = install_cmd.find("sync || true").unwrap();
        let mv_pos = install_cmd.find("mv /boot/kernel8.img.new").unwrap();
        assert!(
            sha_pos < prev_pos && prev_pos < new_pos && new_pos < sync_pos && sync_pos < mv_pos
        );

        assert!(build_install_remote_command(&stage_dir, "bad", &s_sha).is_err());
        assert_eq!(build_reboot_remote_command(), "sudo reboot");

        // Install step requires exit 0 strictly.
        interpret_install_status(Some(0)).unwrap();
        assert!(interpret_install_status(Some(255)).is_err());
        assert!(interpret_install_status(Some(1)).is_err());
        assert!(interpret_install_status(None).is_err());

        // Separate reboot step accepts exit 0 or 255 (connection closed on reboot).
        interpret_reboot_status(Some(0)).unwrap();
        interpret_reboot_status(Some(255)).unwrap();
        assert!(interpret_reboot_status(Some(1)).is_err());
        assert!(interpret_reboot_status(None).is_err());
    }

    #[test]
    fn install_shell_body_executes_atomically_and_rejects_digest_mismatch_or_symlink() {
        let tmp = TempDir::new("sh-exec");
        let boot_dir = tmp.path.join("boot");
        fs::create_dir_all(&boot_dir).unwrap();
        fs::write(boot_dir.join("kernel8.img"), b"old-kernel").unwrap();
        fs::write(boot_dir.join("system.img"), b"old-system").unwrap();

        let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let stage_dir_str = format!("/tmp/ferrite-update.test_{}_{id}", std::process::id());
        let stage_dir = PathBuf::from(&stage_dir_str);
        let _ = fs::remove_dir_all(&stage_dir);
        fs::create_dir_all(&stage_dir).unwrap();
        let _stage_guard = TempDir {
            path: stage_dir.clone(),
        };

        let staged_k = stage_dir.join("kernel8.img");
        let staged_s = stage_dir.join("system.img");
        fs::write(&staged_k, b"new-kernel-v2").unwrap();
        fs::write(&staged_s, b"new-system-v2").unwrap();
        let k_sha = sha256_file(&staged_k).unwrap();
        let s_sha = sha256_file(&staged_s).unwrap();

        // 1. Wrong digest aborts before touching /boot.
        let bad_body = build_install_shell_body(
            boot_dir.to_str().unwrap(),
            &stage_dir_str,
            &"0".repeat(64),
            &s_sha,
        )
        .unwrap();
        let status = ProcessCommand::new("sh")
            .args(["-c", &bad_body])
            .status()
            .unwrap();
        assert!(!status.success());
        assert_eq!(
            fs::read(boot_dir.join("kernel8.img")).unwrap(),
            b"old-kernel"
        );
        assert!(!boot_dir.join("kernel8.img.prev").exists());

        // 2. Symlink in staging dir is refused before touching /boot.
        let real_k = tmp.path.join("real-k");
        fs::write(&real_k, b"new-kernel-v2").unwrap();
        fs::remove_file(&staged_k).unwrap();
        symlink(&real_k, &staged_k).unwrap();
        let sym_body =
            build_install_shell_body(boot_dir.to_str().unwrap(), &stage_dir_str, &k_sha, &s_sha)
                .unwrap();
        let status = ProcessCommand::new("sh")
            .args(["-c", &sym_body])
            .status()
            .unwrap();
        assert!(!status.success());
        assert_eq!(
            fs::read(boot_dir.join("kernel8.img")).unwrap(),
            b"old-kernel"
        );

        // 3. Regular staged files with matching digests install atomically, keep .prev, and clean up.
        fs::remove_file(&staged_k).unwrap();
        fs::write(&staged_k, b"new-kernel-v2").unwrap();
        let good_body =
            build_install_shell_body(boot_dir.to_str().unwrap(), &stage_dir_str, &k_sha, &s_sha)
                .unwrap();
        let status = ProcessCommand::new("sh")
            .args(["-c", &good_body])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read(boot_dir.join("kernel8.img")).unwrap(),
            b"new-kernel-v2"
        );
        assert_eq!(
            fs::read(boot_dir.join("system.img")).unwrap(),
            b"new-system-v2"
        );
        assert_eq!(
            fs::read(boot_dir.join("kernel8.img.prev")).unwrap(),
            b"old-kernel"
        );
        assert_eq!(
            fs::read(boot_dir.join("system.img.prev")).unwrap(),
            b"old-system"
        );
        assert!(!boot_dir.join("kernel8.img.new").exists());
        assert!(!boot_dir.join("system.img.new").exists());
        assert!(!stage_dir.exists());
    }

    #[test]
    fn format_sftp_local_path_handles_leading_dash_spaces_and_rejects_metacharacters() {
        assert_eq!(
            format_sftp_local_path(Path::new("/tmp/out/kernel8.img")).unwrap(),
            "/tmp/out/kernel8.img"
        );
        assert_eq!(
            format_sftp_local_path(Path::new("-kernel8.img")).unwrap(),
            "./-kernel8.img"
        );
        assert_eq!(
            format_sftp_local_path(Path::new("-my build/kernel8.img")).unwrap(),
            "\"./-my build/kernel8.img\""
        );
        assert_eq!(
            format_sftp_local_path(Path::new("/tmp/my build/system.img")).unwrap(),
            "\"/tmp/my build/system.img\""
        );

        for bad in [
            "",
            "bad\npath",
            "bad\rpath",
            "bad\tpath",
            "bad\x07path",
            "bad\"quote",
            "bad'quote",
            "bad\\slash",
            "bad*glob",
            "bad?glob",
            "bad[glob]",
        ] {
            assert!(
                format_sftp_local_path(Path::new(bad)).is_err(),
                "expected rejection for sftp local path: {bad:?}"
            );
        }
    }

    #[test]
    fn parse_args_rejects_root_and_leading_dash_host() {
        let paths = WorkspacePaths::new("/tmp/repo", "/tmp/target");
        let err = parse_args(&paths, &["root@ferrite.local".to_string()]).unwrap_err();
        assert!(err.to_string().contains("root SSH login is disabled"));

        let err = parse_args(&paths, &["alice@-badhost".to_string()]).unwrap_err();
        assert!(err.to_string().contains("invalid target host"));
    }
}
