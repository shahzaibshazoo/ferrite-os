use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn sh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_sh")
}

#[test]
fn review_finding_1_bundled_short_options_ce() {
    let out = Command::new(sh_bin())
        .args(["-ce", "/bin/echo hi; /bin/false; /bin/echo never"])
        .output()
        .expect("spawn sh");
    assert_eq!(
        out.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
}

#[test]
fn review_finding_2_stdin_streams_incrementally_before_eof() {
    let mut child = Command::new(sh_bin())
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sh -s");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    // Send first command and flush WITHOUT closing stdin.
    stdin.write_all(b"/bin/echo first_line\n").unwrap();
    stdin.flush().unwrap();

    // If sh buffers stdin to EOF, reading a line from stdout will block forever.
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap_or(0);
        let _ = tx.send((n, line, reader));
    });

    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok((n, line, mut reader)) => {
            assert!(n > 0, "expected output before EOF");
            assert_eq!(line, "first_line\n");
            // Now test multiline construct + heredoc before closing stdin.
            stdin
                .write_all(b"if /bin/true; then\n/bin/echo second_line\nfi\n")
                .unwrap();
            stdin.flush().unwrap();
            let mut line2 = String::new();
            reader.read_line(&mut line2).unwrap();
            assert_eq!(line2, "second_line\n");
            drop(stdin);
            let status = child.wait().unwrap();
            assert_eq!(status.code(), Some(0));
            handle.join().unwrap();
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("sh -s blocked reading stdin until EOF instead of executing incrementally");
        }
    }
}
