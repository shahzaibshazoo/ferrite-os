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

/// Remote staging path for the uploaded kernel image.
const REMOTE_STAGE_KERNEL: &str = "/tmp/ferrite-update-kernel8.img";

/// Remote staging path for the uploaded system ramdisk image.
const REMOTE_STAGE_SYSTEM: &str = "/tmp/ferrite-update-system.img";

/// Marker printed by the remote install script right before `reboot`.
const INSTALL_DONE_MARKER: &str = "FERRITE_UPDATE_INSTALLED";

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

    println!(
        "update: uploading images to {}@{}:/tmp over sftp (port {})",
        opts.user, opts.host, opts.port
    );
    run_sftp_upload(opts)?;

    println!("update: verifying SHA-256 digests on {}", opts.host);
    let verify_out = run_ssh_capture(opts, &build_verify_remote_command())?;
    if let Err(err) = verify_remote_digests(&verify_out, &kernel_sha, &system_sha) {
        let _ = run_ssh_capture(opts, &build_cleanup_remote_command());
        return Err(err);
    }

    println!(
        "update: installing to {} via sudo (keeping .prev backups)",
        TARGET_BOOT_DIR
    );
    run_remote_install(opts)?;

    if opts.no_reboot {
        println!(
            "update: installed on {} without reboot (--no-reboot)",
            opts.host
        );
    } else {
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

fn build_sftp_batch(kernel: &Path, system: &Path) -> Result<String, XtaskError> {
    let k = format_sftp_local_path(kernel)?;
    let s = format_sftp_local_path(system)?;
    Ok(format!(
        "put {k} {REMOTE_STAGE_KERNEL}\nput {s} {REMOTE_STAGE_SYSTEM}\n"
    ))
}

fn format_sftp_local_path(path: &Path) -> Result<String, XtaskError> {
    let raw = path.to_str().ok_or_else(|| {
        update_err(format!(
            "local image path {} is not valid UTF-8",
            path.display()
        ))
    })?;
    if raw.contains('\n') || raw.contains('\r') || raw.contains('"') {
        return Err(update_err(format!(
            "local image path {} contains characters unsupported by sftp batch mode",
            path.display()
        )));
    }
    if raw.chars().any(char::is_whitespace) {
        Ok(format!("\"{raw}\""))
    } else {
        Ok(raw.to_string())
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

fn build_verify_remote_command() -> String {
    format!("sha256sum {REMOTE_STAGE_KERNEL} {REMOTE_STAGE_SYSTEM}")
}

fn build_cleanup_remote_command() -> String {
    format!("rm -f {REMOTE_STAGE_KERNEL} {REMOTE_STAGE_SYSTEM}")
}

fn build_install_remote_command(no_reboot: bool) -> String {
    let boot_kernel = format!("{TARGET_BOOT_DIR}/{KERNEL_IMAGE_NAME}");
    let boot_kernel_prev = format!("{TARGET_BOOT_DIR}/{KERNEL_IMAGE_PREV_NAME}");
    let boot_system = format!("{TARGET_BOOT_DIR}/{SYSTEM_IMAGE_NAME}");
    let boot_system_prev = format!("{TARGET_BOOT_DIR}/{SYSTEM_IMAGE_PREV_NAME}");

    let mut script = format!(
        "set -e; \
         if [ -f {boot_kernel} ]; then cp {boot_kernel} {boot_kernel_prev}; fi; \
         if [ -f {boot_system} ]; then cp {boot_system} {boot_system_prev}; fi; \
         cp {REMOTE_STAGE_KERNEL} {boot_kernel}; \
         cp {REMOTE_STAGE_SYSTEM} {boot_system}; \
         rm -f {REMOTE_STAGE_KERNEL} {REMOTE_STAGE_SYSTEM}; \
         sync || true; \
         echo {INSTALL_DONE_MARKER}"
    );
    if !no_reboot {
        script.push_str("; reboot");
    }
    format!("sudo sh -c '{script}'")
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
    expected_kernel: &str,
    expected_system: &str,
) -> Result<(), XtaskError> {
    let parsed = parse_sha256sum_output(stdout);

    let remote_kernel = parsed.get(REMOTE_STAGE_KERNEL).ok_or_else(|| {
        update_err(format!(
            "remote sha256sum output did not include {REMOTE_STAGE_KERNEL}"
        ))
    })?;
    if remote_kernel != expected_kernel {
        return Err(update_err(format!(
            "SHA-256 mismatch for {KERNEL_IMAGE_NAME}: local {expected_kernel}, remote {remote_kernel}"
        )));
    }

    let remote_system = parsed.get(REMOTE_STAGE_SYSTEM).ok_or_else(|| {
        update_err(format!(
            "remote sha256sum output did not include {REMOTE_STAGE_SYSTEM}"
        ))
    })?;
    if remote_system != expected_system {
        return Err(update_err(format!(
            "SHA-256 mismatch for {SYSTEM_IMAGE_NAME}: local {expected_system}, remote {remote_system}"
        )));
    }

    Ok(())
}

fn interpret_install_result(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    no_reboot: bool,
) -> Result<(), XtaskError> {
    if exit_code == Some(0) {
        if !stdout.contains(INSTALL_DONE_MARKER) {
            return Err(update_err(
                "remote install exited 0 without confirming installation marker",
            ));
        }
        return Ok(());
    }
    // When reboot closes the SSH connection immediately, OpenSSH exits with 255.
    if !no_reboot && exit_code == Some(255) && stdout.contains(INSTALL_DONE_MARKER) {
        return Ok(());
    }
    let code_str = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".to_string());
    let detail = stderr.trim();
    if detail.is_empty() {
        Err(update_err(format!(
            "remote sudo install failed with exit status {code_str}"
        )))
    } else {
        Err(update_err(format!(
            "remote sudo install failed with exit status {code_str}: {detail}"
        )))
    }
}

fn run_sftp_upload(opts: &UpdateOptions) -> Result<(), XtaskError> {
    let batch = build_sftp_batch(&opts.kernel, &opts.system)?;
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

fn run_remote_install(opts: &UpdateOptions) -> Result<(), XtaskError> {
    let mut args = build_ssh_base_args(opts, true);
    args.push(build_install_remote_command(opts.no_reboot));
    let output = ProcessCommand::new("ssh")
        .args(&args)
        .stdin(Stdio::inherit())
        .output()
        .map_err(|err| XtaskError::io("running ssh sudo install", err))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    interpret_install_result(output.status.code(), &stdout, &stderr, opts.no_reboot)
}

#[cfg(test)]
mod tests {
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

        let good_stdout =
            format!("{k_sha}  {REMOTE_STAGE_KERNEL}\n{s_sha}  {REMOTE_STAGE_SYSTEM}\n");
        verify_remote_digests(&good_stdout, &k_sha, &s_sha).unwrap();

        let bad_hash = "0".repeat(64);
        let bad_stdout =
            format!("{k_sha}  {REMOTE_STAGE_KERNEL}\n{bad_hash}  {REMOTE_STAGE_SYSTEM}\n");
        let err = verify_remote_digests(&bad_stdout, &k_sha, &s_sha).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");

        let missing_stdout = format!("{k_sha}  {REMOTE_STAGE_KERNEL}\n");
        let err = verify_remote_digests(&missing_stdout, &k_sha, &s_sha).unwrap_err();
        assert!(err.to_string().contains(REMOTE_STAGE_SYSTEM), "{err}");
    }

    #[test]
    fn command_builders_and_install_script_preserve_backups_and_reboot_rules() {
        let opts = UpdateOptions {
            user: "adminuser".to_string(),
            host: "ferrite-pi.local".to_string(),
            port: 2222,
            identity: Some(PathBuf::from("/tmp/id_ed25519")),
            kernel: PathBuf::from("/tmp/out/kernel8.img"),
            system: PathBuf::from("/tmp/out/system.img"),
            no_reboot: false,
        };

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

        let batch = build_sftp_batch(&opts.kernel, &opts.system).unwrap();
        assert!(batch.contains("put /tmp/out/kernel8.img /tmp/ferrite-update-kernel8.img"));
        assert!(batch.contains("put /tmp/out/system.img /tmp/ferrite-update-system.img"));

        let install_reboot = build_install_remote_command(false);
        assert!(install_reboot.starts_with("sudo sh -c '"));
        assert!(install_reboot.contains("cp /boot/kernel8.img /boot/kernel8.img.prev"));
        assert!(install_reboot.contains("cp /boot/system.img /boot/system.img.prev"));
        assert!(install_reboot.contains("cp /tmp/ferrite-update-kernel8.img /boot/kernel8.img"));
        assert!(install_reboot.contains("cp /tmp/ferrite-update-system.img /boot/system.img"));
        assert!(install_reboot.contains("reboot"));

        let install_no_reboot = build_install_remote_command(true);
        assert!(!install_no_reboot.contains("reboot"));

        // Exit 255 after marker is accepted when rebooting, rejected when --no-reboot.
        interpret_install_result(Some(0), INSTALL_DONE_MARKER, "", true).unwrap();
        interpret_install_result(Some(255), INSTALL_DONE_MARKER, "Closed", false).unwrap();
        assert!(interpret_install_result(Some(255), INSTALL_DONE_MARKER, "Closed", true).is_err());
        assert!(interpret_install_result(Some(255), "", "Connection refused", false).is_err());
        assert!(interpret_install_result(Some(1), "", "sudo: sorry", false).is_err());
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
