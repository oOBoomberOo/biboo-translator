//! Running external programs (docker, wsl, nvidia-smi) without console windows and
//! always with a timeout.

use std::ffi::OsStr;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
    /// stdout and stderr together, trimmed, for logs and "Show details".
    pub fn combined(&self) -> String {
        let mut s = self.stdout.trim().to_string();
        let e = self.stderr.trim();
        if !e.is_empty() {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(e);
        }
        s
    }
}

#[derive(Debug)]
pub enum CmdError {
    /// The program does not exist (not on PATH).
    NotFound,
    TimedOut(Duration),
    Io(std::io::Error),
}

impl std::fmt::Display for CmdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CmdError::NotFound => write!(f, "command not found"),
            CmdError::TimedOut(d) => write!(f, "timed out after {}s", d.as_secs()),
            CmdError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CmdError {}

pub fn command<S: AsRef<OsStr>>(program: S) -> Command {
    let mut cmd = Command::new(program);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// wsl.exe writes its own messages as UTF-16LE; everything else is UTF-8.
pub fn decode(bytes: &[u8]) -> String {
    let looks_utf16 = bytes.len() >= 4 && {
        let zeros = bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
        zeros * 2 >= bytes.len() / 2
    };
    if looks_utf16 {
        let start = if bytes.starts_with(&[0xFF, 0xFE]) {
            2
        } else {
            0
        };
        let units: Vec<u16> = bytes[start..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(crate::fsutil::strip_bom(bytes)).into_owned()
    }
}

pub async fn run<I, S>(program: &str, args: I, timeout: Duration) -> Result<CmdOutput, CmdError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = command(program);
    cmd.args(args);
    run_cmd(cmd, timeout).await
}

pub async fn run_cmd(mut cmd: Command, timeout: Duration) -> Result<CmdOutput, CmdError> {
    let child = cmd.spawn().map_err(map_spawn)?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(CmdOutput {
            code: out.status.code(),
            stdout: decode(&out.stdout),
            stderr: decode(&out.stderr),
        }),
        Ok(Err(e)) => Err(CmdError::Io(e)),
        // Dropping the future drops the child, and kill_on_drop ends it.
        Err(_) => Err(CmdError::TimedOut(timeout)),
    }
}

fn map_spawn(e: std::io::Error) -> CmdError {
    if e.kind() == std::io::ErrorKind::NotFound {
        CmdError::NotFound
    } else {
        CmdError::Io(e)
    }
}

/// Runs a command and hands every output line (stdout and stderr) to `on_line`.
/// The last 200 lines are returned in `stdout` for error reporting.
pub async fn run_streaming(
    mut cmd: Command,
    timeout: Duration,
    mut on_line: impl FnMut(&str) + Send,
) -> Result<CmdOutput, CmdError> {
    let mut child = cmd.spawn().map_err(map_spawn)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    if let Some(s) = stdout {
        spawn_reader(s, tx.clone());
    }
    if let Some(s) = stderr {
        spawn_reader(s, tx.clone());
    }
    drop(tx);

    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let work = async {
        while let Some(line) = rx.recv().await {
            on_line(&line);
            tail.push_back(line);
            if tail.len() > 200 {
                tail.pop_front();
            }
        }
        child.wait().await
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(Ok(status)) => Ok(CmdOutput {
            code: status.code(),
            stdout: tail.into_iter().collect::<Vec<_>>().join("\n"),
            stderr: String::new(),
        }),
        Ok(Err(e)) => Err(CmdError::Io(e)),
        Err(_) => Err(CmdError::TimedOut(timeout)),
    }
}

fn spawn_reader<R: AsyncRead + Unpin + Send + 'static>(
    r: R,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
) {
    tokio::spawn(async move {
        // Bytes, not `lines()`: that stops at the first line that is not valid UTF-8
        // (a file name in docker's output, a console code page), losing the rest of the
        // output and leaving the pipe unread.
        let mut reader = BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if buf.last() == Some(&b'\n') {
                buf.pop();
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
            }
            if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_wsl_utf16() {
        let text = "Windows Subsystem for Linux has no installed distributions.";
        let bytes: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode(&bytes), text);
        assert_eq!(decode("plain".as_bytes()), "plain");
    }

    #[tokio::test]
    async fn output_after_invalid_utf8_is_still_read() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let bytes: &[u8] = b"one\r\nbad \xff\xfe bytes\ntwo\n\nlast without newline";
        spawn_reader(std::io::Cursor::new(bytes.to_vec()), tx);
        let mut lines = Vec::new();
        while let Some(l) = rx.recv().await {
            lines.push(l);
        }
        assert_eq!(
            lines,
            [
                "one",
                "bad \u{FFFD}\u{FFFD} bytes",
                "two",
                "",
                "last without newline"
            ]
        );
    }

    #[tokio::test]
    async fn missing_program_is_not_found() {
        let r = run(
            "biboo-definitely-not-a-program",
            ["x"],
            Duration::from_secs(5),
        )
        .await;
        assert!(matches!(r, Err(CmdError::NotFound)));
    }
}
