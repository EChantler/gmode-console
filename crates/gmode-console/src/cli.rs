//! The client side of `gmode restart`, `gmode log` and `gmode screenshot`: one request to the running
//! supervisor, one reply.

use anyhow::{Context, Result, bail};
use gmode_protocol::{CliRequest, CliResponse, Hello};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

/// Sends `req` and prints the reply: stdout and exit status 0 on success, stderr and 1 otherwise.
pub fn run(req: CliRequest) -> Result<i32> {
    let addr = gmode_addr()?;
    let mut stream = TcpStream::connect(&addr)
        .with_context(|| format!("gmode isn't running (nothing listens at {addr})"))?;
    stream.write_all(gmode_protocol::line(&Hello::Cli(req)).as_bytes())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    if reply.trim().is_empty() {
        bail!("gmode closed the connection without replying");
    }
    let resp: CliResponse =
        gmode_protocol::parse(&reply).with_context(|| format!("bad reply from gmode: {reply}"))?;
    if resp.ok {
        println!("{}", resp.output);
        Ok(0)
    } else {
        eprintln!("{}", resp.output);
        Ok(1)
    }
}

/// `GMODE_ADDR`, else the port in `.gmode/port` in the current directory or the nearest parent that has one.
fn gmode_addr() -> Result<String> {
    if let Ok(addr) = std::env::var("GMODE_ADDR")
        && !addr.is_empty()
    {
        return Ok(addr);
    }
    let cwd = std::env::current_dir()?;
    for dir in cwd.ancestors() {
        if let Ok(port) = std::fs::read_to_string(dir.join(".gmode").join("port")) {
            return Ok(format!("127.0.0.1:{}", port.trim()));
        }
    }
    bail!(
        "gmode isn't running: GMODE_ADDR isn't set and there's no .gmode/port here or in a parent directory"
    )
}
