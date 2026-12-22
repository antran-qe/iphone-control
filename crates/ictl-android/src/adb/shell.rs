//! Running commands on a device: `shell,v2` (separate stdout, stderr and exit code), `exec`
//! (raw bytes, for `screencap -p`), `getprop`, and a long-running shell session.
//!
//! A shell v2 stream is a sequence of packets: 1 byte id, a `u32` little-endian length, then that
//! many bytes of data. `1` is stdout, `2` is stderr, `3` is the exit code (one byte). The device
//! also understands `0` (stdin) and `4` (close stdin) coming the other way.

use super::{Adb, AdbError, AdbStream, AdbTarget};
use std::collections::BTreeMap;
use std::io;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

const ID_STDOUT: u8 = 1;
const ID_STDERR: u8 = 2;
const ID_EXIT: u8 = 3;
const ID_CLOSE_STDIN: u8 = 4;

/// adb's own packets stay far below this; a bigger length means the stream is not shell v2.
const MAX_PACKET: usize = 16 * 1024 * 1024;

/// What a command wrote, and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

impl ShellOutput {
    /// stdout as text: invalid UTF-8 is replaced, and `\r` is dropped (a tty would add one before
    /// each `\n`; `raw` does not, but a command may print its own).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).replace('\r', "")
    }
}

#[derive(Debug)]
enum Packet {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exit(i32),
}

/// Takes shell v2 packets off a stream. The bytes read so far are kept here, so a `next` that is
/// dropped half-way (a `select!`, a timeout) loses nothing: the next call carries on.
#[derive(Debug)]
struct PacketReader<R> {
    stream: R,
    buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> PacketReader<R> {
    fn new(stream: R) -> Self {
        Self { stream, buf: Vec::new() }
    }

    /// The next packet, or `None` when the stream ended between two packets.
    async fn next(&mut self) -> Result<Option<Packet>, AdbError> {
        loop {
            if let Some(packet) = take_packet(&mut self.buf)? {
                return Ok(Some(packet));
            }
            // `read_buf` is cancel-safe: it either reads into `buf` or reads nothing.
            if self.stream.read_buf(&mut self.buf).await? == 0 {
                return if self.buf.is_empty() {
                    Ok(None)
                } else {
                    Err(io::Error::from(io::ErrorKind::UnexpectedEof).into())
                };
            }
        }
    }
}

/// Take one complete packet off the front of `buf`, or `None` when more bytes must arrive first.
fn take_packet(buf: &mut Vec<u8>) -> Result<Option<Packet>, AdbError> {
    let Some(&[id, l0, l1, l2, l3]) = buf.first_chunk::<5>() else {
        return Ok(None);
    };
    let len = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    if len > MAX_PACKET {
        return Err(AdbError::Protocol(format!("shell packet of {len} bytes")));
    }
    if buf.len() < 5 + len {
        return Ok(None);
    }
    let data = buf[5..5 + len].to_vec();
    buf.drain(..5 + len);
    match id {
        ID_STDOUT => Ok(Some(Packet::Stdout(data))),
        ID_STDERR => Ok(Some(Packet::Stderr(data))),
        ID_EXIT => match data.first() {
            Some(&code) => Ok(Some(Packet::Exit(i32::from(code)))),
            None => Err(AdbError::Protocol("shell exit packet without a code".into())),
        },
        other => Err(AdbError::Protocol(format!("unexpected shell packet id {other}"))),
    }
}

/// The stream ended with no exit packet: the shell was cut off.
fn no_exit() -> AdbError {
    AdbError::Protocol("the shell stream ended without an exit code".into())
}

fn timed_out() -> AdbError {
    io::Error::from(io::ErrorKind::TimedOut).into()
}

/// Tell the device nobody will type: a command that reads stdin (`cat`) would wait forever.
/// Best effort; if the stream is already gone, reading reports it.
async fn close_stdin(stream: &mut AdbStream) {
    let _ = stream.write_all(&[ID_CLOSE_STDIN, 0, 0, 0, 0]).await;
}

/// Quote for `sh`, so a key or path is one word whatever it holds.
pub(crate) fn sh_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

impl Adb {
    /// Run `cmd` through the device's shell (service `shell,v2,raw:`). Fails with an `Io` error of
    /// kind `TimedOut` when it has not exited after `timeout`, connecting included. A command that
    /// exits non-zero is not an error here: see [`ShellOutput::code`].
    pub async fn shell(
        &self,
        target: impl Into<AdbTarget>,
        cmd: &str,
        timeout: Duration,
    ) -> Result<ShellOutput, AdbError> {
        let target = target.into();
        tokio::time::timeout(timeout, async {
            let mut stream = self.open(&target, &format!("shell,v2,raw:{cmd}")).await?;
            close_stdin(&mut stream).await;
            let mut packets = PacketReader::new(stream);
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            loop {
                match packets.next().await? {
                    Some(Packet::Stdout(data)) => stdout.extend_from_slice(&data),
                    Some(Packet::Stderr(data)) => stderr.extend_from_slice(&data),
                    Some(Packet::Exit(code)) => return Ok(ShellOutput { stdout, stderr, code }),
                    None => return Err(no_exit()),
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err(timed_out()))
    }

    /// Run `cmd` with service `exec:` and read its output, binary and unframed, to the end of the
    /// stream. There is no exit code on this path: `screencap -p` is what it is for.
    pub async fn exec(&self, target: impl Into<AdbTarget>, cmd: &str, timeout: Duration) -> Result<Vec<u8>, AdbError> {
        let target = target.into();
        tokio::time::timeout(timeout, async {
            let mut stream = self.open(&target, &format!("exec:{cmd}")).await?;
            let mut out = Vec::new();
            stream.read_to_end(&mut out).await?;
            Ok(out)
        })
        .await
        .unwrap_or_else(|_| Err(timed_out()))
    }

    /// One system property; empty when it is not set.
    pub async fn getprop(&self, target: impl Into<AdbTarget>, key: &str) -> Result<String, AdbError> {
        let out = self.getprop_cmd(target.into(), &format!("getprop {}", sh_quote(key))).await?;
        Ok(out.trim_end_matches('\n').to_string())
    }

    /// Every system property.
    pub async fn getprops(&self, target: impl Into<AdbTarget>) -> Result<BTreeMap<String, String>, AdbError> {
        Ok(parse_getprop(&self.getprop_cmd(target.into(), "getprop").await?))
    }

    async fn getprop_cmd(&self, target: AdbTarget, cmd: &str) -> Result<String, AdbError> {
        let out = self.shell(target, cmd, Duration::from_secs(10)).await?;
        if out.code != 0 {
            return Err(AdbError::Failed(format!(
                "`{cmd}` exited with {}: {}",
                out.code,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(out.text())
    }

    /// Start `cmd` and return at once, for something that runs as long as a session does
    /// (`am instrument -w ...`). [`ShellChild::wait`] reads its output away so the device never
    /// blocks on a full socket, and keeps the last [`OUTPUT_TAIL`] bytes of it for
    /// [`ShellChild::output_tail`].
    pub async fn shell_spawn(&self, target: impl Into<AdbTarget>, cmd: &str) -> Result<ShellChild, AdbError> {
        let mut stream = self.open(&target.into(), &format!("shell,v2,raw:{cmd}")).await?;
        close_stdin(&mut stream).await;
        Ok(ShellChild { packets: PacketReader::new(stream), exit: None, tail: Vec::new() })
    }
}

/// How much of a spawned command's output [`ShellChild`] keeps: enough for an error message
/// (`am instrument` says why it failed in its last lines), not a log.
pub const OUTPUT_TAIL: usize = 4096;

/// A command started by [`Adb::shell_spawn`].
#[derive(Debug)]
pub struct ShellChild {
    packets: PacketReader<AdbStream>,
    /// Set once the exit packet came, so a second `wait` has something to say.
    exit: Option<i32>,
    /// The last [`OUTPUT_TAIL`] bytes of stdout and stderr, in the order they arrived.
    tail: Vec<u8>,
}

impl ShellChild {
    /// Wait for the command to exit and return its exit code, again and again if asked: the code
    /// is kept. Cancel-safe: dropping the future (a timeout, a `select!`) and calling `wait` again
    /// carries on where it stopped. A stream that ends without an exit code is an error.
    pub async fn wait(&mut self) -> Result<i32, AdbError> {
        if let Some(code) = self.exit {
            return Ok(code);
        }
        loop {
            match self.packets.next().await? {
                Some(Packet::Exit(code)) => {
                    self.exit = Some(code);
                    return Ok(code);
                }
                Some(Packet::Stdout(data) | Packet::Stderr(data)) => self.keep(&data),
                None => return Err(no_exit()),
            }
        }
    }

    /// What the command printed last (at most [`OUTPUT_TAIL`] bytes, stdout and stderr together),
    /// as text. It grows only while [`ShellChild::wait`] runs, since that is what reads the
    /// stream: ask after `wait` returned or was given up on.
    pub fn output_tail(&self) -> String {
        String::from_utf8_lossy(&self.tail).replace('\r', "")
    }

    fn keep(&mut self, data: &[u8]) {
        self.tail.extend_from_slice(data);
        if let Some(extra) = self.tail.len().checked_sub(OUTPUT_TAIL) {
            self.tail.drain(..extra);
        }
    }

    /// Drop the stream. This is not a reliable way to stop the command: on an emulator it ended
    /// the `am` client but left the instrumented agent running and answering. To be sure, stop
    /// the package itself (`am force-stop`), as [`crate::agent::start`] does before it starts.
    pub fn kill(self) {
        drop(self);
    }
}

/// Parse `getprop`'s listing: `[key]: [value]`, one per line. A value that holds newlines runs on
/// over the next lines until the closing `]`.
pub(super) fn parse_getprop(text: &str) -> BTreeMap<String, String> {
    let mut props = BTreeMap::new();
    let mut open: Option<(String, String)> = None;
    for line in text.lines() {
        if let Some((key, mut value)) = open.take() {
            value.push('\n');
            value.push_str(line);
            match value.strip_suffix(']') {
                Some(done) => {
                    props.insert(key, done.to_string());
                }
                None => open = Some((key, value)),
            }
            continue;
        }
        let Some((key, rest)) = line.strip_prefix('[').and_then(|l| l.split_once("]: [")) else {
            continue;
        };
        match rest.strip_suffix(']') {
            Some(value) => {
                props.insert(key.to_string(), value.to_string());
            }
            None => open = Some((key.to_string(), rest.to_string())),
        }
    }
    // The listing ended inside a value: keep what there is rather than lose the key.
    if let Some((key, value)) = open {
        props.insert(key, value);
    }
    props
}
