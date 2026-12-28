//! Reading operands: a file name, or `-` for standard input.

use alloc::vec;

use fe_ulib::fs::File;
use fe_ulib::io::{self, BufReader, stdin};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result};

/// Size of the blocks in which data is moved.
pub const BLOCK: usize = 64 * 1024;

/// An open operand.
pub enum Input {
    /// A named file.
    File(File),
    /// Standard input.
    Stdin,
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        loop {
            let result = match self {
                Input::File(f) => f.read(buf),
                Input::Stdin => stdin().read(buf),
            };
            if result != Err(Errno::EINTR) {
                return result;
            }
        }
    }
}

/// Open an operand.
pub fn open(name: &str) -> Result<Input> {
    if name == "-" {
        Ok(Input::Stdin)
    } else {
        File::open(name).map(Input::File)
    }
}

/// Open an operand for reading line by line.
pub fn open_buffered(name: &str) -> Result<BufReader<Input>> {
    Ok(BufReader::with_capacity(BLOCK, open(name)?))
}

/// The name of an operand in messages and headers.
pub fn display_name(name: &str) -> &str {
    if name == "-" { "standard input" } else { name }
}

/// The operands, or standard input when there are none.
pub fn or_stdin(names: &[String]) -> Vec<String> {
    if names.is_empty() {
        vec![String::from("-")]
    } else {
        names.to_vec()
    }
}

/// Give every block of the input to `use_block`.
pub fn blocks(input: &mut impl Read, mut use_block: impl FnMut(&[u8])) -> Result<()> {
    let mut buf = vec![0; BLOCK];
    loop {
        match input.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => use_block(&buf[..n]),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
}

/// Read until `buf` is full or the input ends and return the length.
pub fn fill(input: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut at = 0;
    while at < buf.len() {
        match input.read(&mut buf[at..]) {
            Ok(0) => break,
            Ok(n) => at += n,
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(at)
}

/// Read the next record that ends in `delimiter` into `line`, without the
/// delimiter. `None` at the end, `Some(false)` for a last record that has no
/// delimiter.
pub fn next_line(
    input: &mut impl io::BufRead,
    delimiter: u8,
    line: &mut Vec<u8>,
) -> Result<Option<bool>> {
    line.clear();
    if input.read_until(delimiter, line)? == 0 {
        return Ok(None);
    }
    let ended = line.last() == Some(&delimiter);
    if ended {
        line.pop();
    }
    Ok(Some(ended))
}

/// The whole contents of an operand, for the few commands that need it.
pub fn read_all(name: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    open(name)?.read_to_end(&mut out)?;
    Ok(out)
}
