//! Putting files on a device: the `sync:` service (`SEND` a file in `DATA` chunks), and installing
//! an APK with it.
//!
//! After `sync:` the stream carries requests of a 4-byte id and a `u32` little-endian value:
//! `SEND` (value = length of `<path>,<mode>`), `DATA` (length of the chunk), `DONE` (mtime). The
//! device answers `OKAY`, or `FAIL` with a length and a message.

use super::shell::sh_quote;
use super::{Adb, AdbError, AdbStream, AdbTarget};
use std::io;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// adbd refuses a bigger `DATA` chunk.
const CHUNK: usize = 64 * 1024;
/// adbd's limit for the `<path>,<mode>` request.
const MAX_SEND_REQUEST: usize = 1024;
/// A `FAIL` message is a sentence; more than this means the stream is not what we think it is.
const MAX_FAIL_MESSAGE: usize = 64 * 1024;
/// The type bits of a regular file in `st_mode`: adb sends the mode of a whole `stat`.
const S_IFREG: u32 = 0o100_000;

const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for the device's reason after a write on the stream broke.
const FAIL_REASON_TIMEOUT: Duration = Duration::from_secs(1);

impl Adb {
    /// Copy the local file `local` to `remote` on the device `target`, with permission bits `mode`
    /// (`0o644`) and the local file's mtime. A device that refuses (`FAIL`, say a read-only file
    /// system) gives [`AdbError::Failed`] with its message.
    pub async fn push(
        &self,
        target: impl Into<AdbTarget>,
        local: &Path,
        remote: &str,
        mode: u32,
    ) -> Result<(), AdbError> {
        let target = target.into();
        // Before connecting: a missing file or a path that cannot be sent is not an adb problem.
        let mut file = File::open(local).await?;
        let mtime = file.metadata().await?.modified().ok().map_or(0, |t| {
            let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            u32::try_from(secs).unwrap_or(u32::MAX)
        });
        let request = format!("{remote},{}", S_IFREG | mode);
        if request.len() > MAX_SEND_REQUEST {
            return Err(AdbError::Protocol(format!("remote path of {} bytes is too long to send", remote.len())));
        }

        let mut stream = self.open(&target, "sync:").await?;
        if let Err(e) = send_file(&mut stream, &mut file, &request, mtime).await {
            // A device that refuses stops reading, which breaks our writes: its reason is in the
            // stream, and worth more than "broken pipe".
            return match e {
                AdbError::Io(_) => match tokio::time::timeout(FAIL_REASON_TIMEOUT, read_reply(&mut stream)).await {
                    Ok(Err(reason @ AdbError::Failed(_))) => Err(reason),
                    _ => Err(e),
                },
                other => Err(other),
            };
        }
        read_reply(&mut stream).await
    }

    /// Install the APK `apk` for the device's current user: push it to
    /// `/data/local/tmp/ictl-<file name>`, run `pm install -r -g` on it (reinstall, grant the
    /// permissions it declares), and remove the temp file again whatever happened.
    ///
    /// Fails with [`AdbError::Failed`] when `pm`'s output has no `Success` in it. The text is
    /// `pm`'s stdout, then its stderr, each with `\r` removed, joined by one newline when both
    /// have something, and trimmed at both ends: a phone that blocks installs over adb (Samsung's
    /// Auto Blocker) says so there, and `doctor` looks for it. When `pm` printed nothing, the text
    /// says so and gives the exit code.
    ///
    /// The push is bounded by the same 120 s as `pm`, so a frozen adbd cannot hold this call (and
    /// the cleanup after it) forever. A caller that drops the future itself skips the cleanup.
    pub async fn install(&self, target: impl Into<AdbTarget>, apk: &Path) -> Result<(), AdbError> {
        self.install_bounded(&target.into(), apk, INSTALL_TIMEOUT).await
    }

    /// [`Adb::install`] with the limit on the push as a parameter, so a test need not wait 120 s.
    pub(super) async fn install_bounded(
        &self,
        target: &AdbTarget,
        apk: &Path,
        push_timeout: Duration,
    ) -> Result<(), AdbError> {
        let name = apk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "app.apk".into());
        let remote = format!("/data/local/tmp/ictl-{name}");

        let pushed = tokio::time::timeout(push_timeout, self.push(target, apk, &remote, 0o644))
            .await
            .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::TimedOut).into()));
        let result = match pushed {
            Ok(()) => self.pm_install(target, &remote).await,
            Err(e) => Err(e),
        };
        // Best effort: a failing `rm` must not hide why the install did not work.
        let _ = self.shell(target, &format!("rm -f {}", sh_quote(&remote)), CLEANUP_TIMEOUT).await;
        result
    }

    async fn pm_install(&self, target: &AdbTarget, remote: &str) -> Result<(), AdbError> {
        let cmd = format!("pm install -r -g {}", sh_quote(remote));
        let out = self.shell(target, &cmd, INSTALL_TIMEOUT).await?;
        let stdout = out.text();
        let stderr = String::from_utf8_lossy(&out.stderr).replace('\r', "");
        let text =
            [stdout.trim(), stderr.trim()].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join("\n");
        if text.contains("Success") {
            return Ok(());
        }
        if text.is_empty() {
            return Err(AdbError::Failed(ictl_l10n::trf!(
                "pm install 没有输出（退出码 {0}）",
                "pm install printed nothing (exit code {0})",
                out.code
            )));
        }
        Err(AdbError::Failed(text))
    }
}

/// `SEND`, every `DATA` chunk, and `DONE`. The answer is read by the caller.
async fn send_file(stream: &mut AdbStream, file: &mut File, request: &str, mtime: u32) -> Result<(), AdbError> {
    stream.write_all(&request_head(b"SEND", request.len())).await?;
    stream.write_all(request.as_bytes()).await?;

    // Each chunk goes out as one write: its 8-byte header, then room for the data.
    let mut buf = vec![0u8; 8 + CHUNK];
    loop {
        let n = fill(file, &mut buf[8..]).await?;
        if n == 0 {
            break;
        }
        buf[..8].copy_from_slice(&request_head(b"DATA", n));
        stream.write_all(&buf[..8 + n]).await?;
    }

    stream.write_all(&request_head(b"DONE", mtime as usize)).await?;
    stream.flush().await?;
    Ok(())
}

/// A request header: the id and the value (a length, or the mtime for `DONE`).
fn request_head(id: &[u8; 4], value: usize) -> [u8; 8] {
    let mut head = [0u8; 8];
    head[..4].copy_from_slice(id);
    head[4..].copy_from_slice(&u32::try_from(value).expect("a chunk or the mtime fits 32 bits").to_le_bytes());
    head
}

/// Read until `buf` is full or the file ends, so every chunk but the last is a full one.
async fn fill(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]).await? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// The device's answer to a finished upload: `OKAY` and a zero, or `FAIL`, a length and a message.
async fn read_reply(stream: &mut AdbStream) -> Result<(), AdbError> {
    let mut head = [0u8; 8];
    stream.read_exact(&mut head).await?;
    let value = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    match &head[..4] {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            if value > MAX_FAIL_MESSAGE {
                return Err(AdbError::Protocol(format!("sync FAIL message of {value} bytes")));
            }
            let mut message = vec![0u8; value];
            stream.read_exact(&mut message).await?;
            Err(AdbError::Failed(String::from_utf8_lossy(&message).into_owned()))
        }
        other => Err(AdbError::Protocol(format!("expected OKAY or FAIL, got {:?}", String::from_utf8_lossy(other)))),
    }
}
