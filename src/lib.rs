use asynchronous_codec::{BytesMut, Decoder, Encoder};
use smol::{Timer, future};
use std::{env, io, path::PathBuf, time::Duration};

pub fn home() -> PathBuf {
    env::var_os("OMNIWM_CONNECT_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").expect("HOME is unset"))
                .join(".config/omniwm-connect")
        })
}

pub async fn timeout<F: Future>(duration: Duration, work: F) -> io::Result<F::Output> {
    future::or(async { Ok(work.await) }, async {
        Timer::after(duration).await;
        Err(io::ErrorKind::TimedOut.into())
    })
    .await
}

pub fn ipc_codec() -> Lines {
    Lines::new(65535)
}

pub struct Lines {
    limit: usize,
    scanned: usize,
}

impl Lines {
    pub fn new(limit: usize) -> Self {
        Self { limit, scanned: 0 }
    }
}

impl Decoder for Lines {
    type Item = String;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> io::Result<Option<String>> {
        let newline = src[self.scanned..].iter().position(|&b| b == b'\n');
        let len = newline.map_or(src.len(), |n| n + self.scanned);
        if len > self.limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
        }
        if newline.is_none() {
            self.scanned = len;
            return Ok(None);
        }
        self.scanned = 0;
        let line = src.split_to(len + 1);
        let text = str::from_utf8(&line[..len])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Some(text.strip_suffix('\r').unwrap_or(text).to_owned()))
    }

    fn decode_eof(&mut self, src: &mut BytesMut) -> io::Result<Option<String>> {
        if src.is_empty() || src.as_ref() == b"\r" {
            src.clear();
            return Ok(None);
        }
        src.extend_from_slice(b"\n");
        self.decode(src)
    }
}

impl Encoder for Lines {
    type Item<'a> = String;
    type Error = io::Error;

    fn encode(&mut self, line: String, dst: &mut BytesMut) -> io::Result<()> {
        dst.extend_from_slice(line.as_bytes());
        dst.extend_from_slice(b"\n");
        Ok(())
    }
}

#[test]
fn bounded_lines() {
    let mut codec = Lines::new(4);
    let mut buf = BytesMut::from("12");
    assert_eq!(codec.decode(&mut buf).unwrap(), None);
    buf.extend_from_slice(b"34\nA\r\n12345");
    assert_eq!(codec.decode(&mut buf).unwrap().as_deref(), Some("1234"));
    assert_eq!(codec.decode(&mut buf).unwrap().as_deref(), Some("A"));
    assert!(codec.decode(&mut buf).is_err());
    assert!(codec.decode(&mut BytesMut::from("12345\n")).is_err());
    let mut last = BytesMut::from("last");
    assert_eq!(codec.decode(&mut last).unwrap(), None);
    assert_eq!(
        codec.decode_eof(&mut last).unwrap().as_deref(),
        Some("last")
    );
    assert!(codec.decode(&mut BytesMut::from(&b"\xff\n"[..])).is_err());
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Notification {
    pub device: String,
    pub id: String,
    pub app: String,
    pub title: String,
    pub text: String,
    pub silent: bool,
    pub clearable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(
        default,
        rename = "requestReplyId",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_id: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub enum NotificationCommand {
    Show(Notification, bool),
    Remove(String),
}
