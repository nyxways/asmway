//! The files of a zip, as a jar is one.

use super::LoadError;

const DAMAGED: LoadError = LoadError::Damaged("jar");
/// Of all files of one jar together. A damaged or hostile one can claim any size.
const MOST_BYTES: usize = 1 << 30;

/// The contents of the files that `wanted` takes, in the order of the directory.
pub(super) fn files(zip: &[u8], wanted: impl Fn(&str) -> bool) -> Result<Vec<Vec<u8>>, LoadError> {
    // The end record is followed by a comment of up to 65,535 bytes.
    let from = zip.len().saturating_sub(65_557);
    let end =
        zip.get(from..).and_then(|tail| tail.windows(4).rposition(|bytes| bytes == b"PK\x05\x06")).ok_or(DAMAGED)?
            + from;
    let count = u16_at(zip, end + 10).ok_or(DAMAGED)?;
    let mut at = u32_at(zip, end + 16).ok_or(DAMAGED)?;
    if count == u16::MAX || at == u32::MAX as usize {
        return Err(LoadError::Damaged("jar: zip64 is not read"));
    }
    let mut found = Vec::new();
    let mut left = MOST_BYTES;
    for _ in 0..count {
        let entry = zip.get(at..).filter(|entry| entry.starts_with(b"PK\x01\x02")).ok_or(DAMAGED)?;
        let method = u16_at(entry, 10).ok_or(DAMAGED)?;
        let packed = u32_at(entry, 20).ok_or(DAMAGED)?;
        let name_len = usize::from(u16_at(entry, 28).ok_or(DAMAGED)?);
        let extra = usize::from(u16_at(entry, 30).ok_or(DAMAGED)?);
        let comment = usize::from(u16_at(entry, 32).ok_or(DAMAGED)?);
        let local = u32_at(entry, 42).ok_or(DAMAGED)?;
        let name = entry.get(46..46 + name_len).ok_or(DAMAGED)?;
        at += 46 + name_len + extra + comment;
        if !wanted(&String::from_utf8_lossy(name)) {
            continue;
        }
        let header = zip.get(local..).filter(|header| header.starts_with(b"PK\x03\x04")).ok_or(DAMAGED)?;
        let skip =
            30 + usize::from(u16_at(header, 26).ok_or(DAMAGED)?) + usize::from(u16_at(header, 28).ok_or(DAMAGED)?);
        let data = header.get(skip..).and_then(|data| data.get(..packed)).ok_or(DAMAGED)?;
        let content = match method {
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, left).map_err(|_| DAMAGED)?,
            _ => return Err(DAMAGED),
        };
        left = left.checked_sub(content.len()).ok_or(DAMAGED)?;
        found.push(content);
    }
    Ok(found)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..)?.first_chunk().map(|bytes| u16::from_le_bytes(*bytes))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    let number = bytes.get(at..)?.first_chunk().map(|bytes| u32::from_le_bytes(*bytes))?;
    usize::try_from(number).ok()
}
