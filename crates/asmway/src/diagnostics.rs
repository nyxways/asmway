//! The diagnostics channel of a running .NET program: it records events while one watches it.

use std::io::{self, Read, Write};
use std::thread::{self, JoinHandle};

/// How the runtime starts each message.
const MAGIC: &[u8; 14] = b"DOTNET_IPC_V1\0";
const HEADER: usize = 20;
const EVENT_PIPE: u8 = 2;
const STOP: u8 = 1;
const COLLECT: u8 = 3;
const SERVER: u8 = 0xff;
const FINE: u8 = 0;
/// The format of `.nettrace`.
const NETTRACE: u32 = 1;
const BUFFER_MB: u32 = 256;
const VERBOSE: u32 = 5;
const NEEDS: &str = "the process gives no diagnostics: it has to be .NET 5 or newer, started by this user";

#[cfg(windows)]
type Channel = std::fs::File;
#[cfg(unix)]
type Channel = std::os::unix::net::UnixStream;

#[cfg(windows)]
fn connect(process: u32) -> io::Result<Channel> {
    let name = format!(r"\\.\pipe\dotnet-diagnostic-{process}");
    std::fs::OpenOptions::new().read(true).write(true).open(name)
}

#[cfg(unix)]
fn connect(process: u32) -> io::Result<Channel> {
    // The socket is in the folder for temporary files of the program, which can be another than ours.
    let environment = std::fs::read(format!("/proc/{process}/environ")).unwrap_or_default();
    let folder = environment
        .split(|&byte| byte == 0)
        .find_map(|one| one.strip_prefix(b"TMPDIR="))
        .map_or_else(|| "/tmp".into(), |folder| String::from_utf8_lossy(folder).into_owned());
    let start = format!("dotnet-diagnostic-{process}-");
    let found = std::fs::read_dir(folder)?.flatten().find(|entry| {
        let name = entry.file_name();
        name.to_str().is_some_and(|name| name.starts_with(&start) && name.ends_with("-socket"))
    });
    Channel::connect(found.ok_or(io::ErrorKind::NotFound)?.path())
}

fn message(command: u8, payload: &[u8]) -> Vec<u8> {
    let size = u16::try_from(HEADER + payload.len()).unwrap_or(u16::MAX);
    let mut message = MAGIC.to_vec();
    message.extend(size.to_le_bytes());
    message.extend([EVENT_PIPE, command, 0, 0]);
    message.extend(payload);
    message
}

/// The request to record the events of `provider` with these keywords, and at the end what was made before.
fn collect(provider: &str, keywords: u64) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend(BUFFER_MB.to_le_bytes());
    payload.extend(NETTRACE.to_le_bytes());
    payload.push(1);
    payload.extend(1_u32.to_le_bytes());
    payload.extend(keywords.to_le_bytes());
    payload.extend(VERBOSE.to_le_bytes());
    let name: Vec<u16> = provider.encode_utf16().chain([0]).collect();
    payload.extend(u32::try_from(name.len()).unwrap_or_default().to_le_bytes());
    payload.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
    // No filter.
    payload.extend(0_u32.to_le_bytes());
    message(COLLECT, &payload)
}

/// The number of the session in the answer.
fn answer(channel: &mut impl Read) -> Option<u64> {
    let mut header = [0; HEADER];
    channel.read_exact(&mut header).ok()?;
    let [.., low, high, set, id, _, _] = header;
    let mut payload = vec![0; usize::from(u16::from_le_bytes([low, high])).checked_sub(HEADER)?];
    channel.read_exact(&mut payload).ok()?;
    (header.starts_with(MAGIC) && set == SERVER && id == FINE)
        .then(|| payload.first_chunk().copied())?
        .map(u64::from_le_bytes)
}

/// A recording that goes on.
pub(crate) struct Session {
    process: u32,
    id: u64,
    /// Takes what the runtime sends, which would otherwise wait for room.
    reader: JoinHandle<Vec<u8>>,
}

impl Session {
    pub(crate) fn start(process: u32, provider: &str, keywords: u64) -> Result<Self, String> {
        let mut channel = connect(process).map_err(|_| NEEDS.to_owned())?;
        channel.write_all(&collect(provider, keywords)).map_err(|_| NEEDS.to_owned())?;
        let id = answer(&mut channel).ok_or_else(|| "the runtime refused to record".to_owned())?;
        let reader = thread::spawn(move || {
            let mut trace = Vec::new();
            // A program that ends closes the channel; what came until then is what there is.
            let _ = channel.read_to_end(&mut trace);
            trace
        });
        Ok(Self { process, id, reader })
    }

    /// Ends the recording and gives it.
    pub(crate) fn stop(self) -> Result<Vec<u8>, String> {
        // A program that has ended has closed its side already.
        if let Ok(mut channel) = connect(self.process) {
            let told = channel.write_all(&message(STOP, &self.id.to_le_bytes()));
            if told.is_ok() {
                let _ = answer(&mut channel);
            }
        }
        self.reader.join().map_err(|_| "could not read what the runtime recorded".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_says_its_size_and_the_answer_gives_the_session() {
        let request = collect("P", 0x21018);
        assert_eq!(request.len(), 20 + 4 + 4 + 1 + 4 + 8 + 4 + 4 + 4 + 4);
        assert_eq!(request.get(14..18), Some(&[request.len() as u8, 0, 2, 3][..]));

        let mut reply = MAGIC.to_vec();
        reply.extend([28, 0, 0xff, 0, 0, 0]);
        reply.extend(7_u64.to_le_bytes());
        assert_eq!(answer(&mut reply.as_slice()), Some(7));
        reply.truncate(27);
        assert_eq!(answer(&mut reply.as_slice()), None);
    }
}
