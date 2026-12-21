//! What a recording's container says that symphonia does not read: when
//! it was recorded (QuickTime's `mvhd`, a WAV's Broadcast Wave `bext`), and
//! which of its decoded samples are the recording (the track's edit list,
//! `elst`, else Apple's `iTunSMPB`), so an AAC file's priming and padding,
//! up to a fifth of a second of silence, are not joined into the meeting.
//!
//! The dates: a WAV's `bext` origination, and a movie's creation date in
//! `mvhd`. Only the boxes and chunks these need are read; anything
//! malformed reads
//! as absent.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use attune_core::date::Timestamp;

/// Seconds from 1904-01-01, QuickTime's epoch, to 1970-01-01.
const QUICKTIME_EPOCH: i64 = 2_082_844_800;

/// The most of a `moov` box read into memory; a real one is far smaller.
const MAX_MOOV: u64 = 64 << 20;

/// The samples of a decoded track that are the recording, at its sample
/// rate: skip the first `skip`, then keep `keep`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Trim {
    pub skip: u64,
    pub keep: u64,
}

/// When an MP4 or QuickTime file says its movie was created (`mvhd`, UTC).
pub(super) fn movie_created(path: &Path) -> Option<Timestamp> {
    let moov = moov(path)?;
    let mvhd = child(&moov, b"mvhd")?;
    let seconds = match *mvhd.first()? {
        0 => i64::from(u32::from_be_bytes(mvhd.get(4..8)?.try_into().ok()?)),
        1 => i64::try_from(u64::from_be_bytes(mvhd.get(4..12)?.try_into().ok()?)).ok()?,
        _ => return None,
    };
    (seconds > 0).then(|| Timestamp::from_unix(seconds - QUICKTIME_EPOCH))
}

/// The samples of the file's `track`th track (symphonia's track id, its
/// order in the `moov`) that are the recording, at `rate`: its one edit,
/// else the `iTunSMPB` tag Apple's AAC encoder writes. `None` when the file
/// says neither.
pub(super) fn trim(path: &Path, track: usize, rate: u32) -> Option<Trim> {
    let moov = moov(path)?;
    let trak = children(&moov)
        .filter(|(kind, _)| kind == b"trak")
        .nth(track)?
        .1;
    edit(&moov, trak, rate).or_else(|| itunsmpb(&moov))
}

/// A track's edit list as a trim, when it has one edit into its media (an
/// empty edit before it, a delay, is not silence to keep).
fn edit(moov: &[u8], trak: &[u8], rate: u32) -> Option<Trim> {
    let elst = child(child(trak, b"edts")?, b"elst")?;
    let (version, count) = (*elst.first()?, be_u32(elst.get(4..8)?)?);
    let width = if version == 1 { 8 } else { 4 };
    let entry = 2 * width + 4;
    let max_entries = elst.len().saturating_sub(8) / entry;
    let mut edits = (0..(count as usize).min(max_entries)).filter_map(|index| {
        let at = 8 + index * entry;
        let field = |offset: usize| -> Option<i64> {
            let bytes = elst.get(at + offset..at + offset + width)?;
            Some(if width == 8 {
                i64::from_be_bytes(bytes.try_into().ok()?)
            } else {
                i64::from(i32::from_be_bytes(bytes.try_into().ok()?))
            })
        };
        let (duration, media_time) = (field(0)?, field(width)?);
        // An empty edit (media time -1) is a delay, not the track's sound.
        (media_time >= 0).then_some((duration, media_time))
    });
    let (duration, media_time) = edits.next()?;
    if edits.next().is_some() || duration <= 0 {
        return None;
    }
    let movie_scale = timescale(child(moov, b"mvhd")?)?;
    let media_scale = timescale(child(child(trak, b"mdia")?, b"mdhd")?)?;
    let at_rate = |value: i64, scale: u64| {
        u64::try_from(value)
            .ok()?
            .checked_mul(u64::from(rate))
            .map(|v| v / scale)
    };
    Some(Trim {
        skip: at_rate(media_time, media_scale)?,
        keep: at_rate(duration, movie_scale)?,
    })
}

/// A `mvhd` or `mdhd` box's time scale (units a second).
fn timescale(header: &[u8]) -> Option<u64> {
    let at = if *header.first()? == 1 { 20 } else { 12 };
    let scale = u64::from(be_u32(header.get(at..at + 4)?)?);
    (scale > 0).then_some(scale)
}

/// Apple's gapless tag (`----:com.apple.iTunes:iTunSMPB` in
/// `udta/meta/ilst`): hex fields, the second the priming samples, the
/// fourth the samples that are the recording.
fn itunsmpb(moov: &[u8]) -> Option<Trim> {
    let meta = child(child(moov, b"udta")?, b"meta")?;
    // An MP4 `meta` is a full box (four bytes of version and flags); a
    // QuickTime one starts with its children.
    let meta = if meta.get(4..8) == Some(b"hdlr") {
        meta
    } else {
        meta.get(4..)?
    };
    children(child(meta, b"ilst")?)
        .filter(|(kind, _)| kind == b"----")
        .find_map(|(_, tag)| {
            let name = child(tag, b"name")?.get(4..)?;
            if name != b"iTunSMPB" {
                return None;
            }
            // `data`: four bytes of type, four of locale, then the text.
            let text = std::str::from_utf8(child(tag, b"data")?.get(8..)?).ok()?;
            let fields: Vec<u64> = text
                .split_whitespace()
                .map(|field| u64::from_str_radix(field, 16).ok())
                .collect::<Option<_>>()?;
            let (skip, keep) = (*fields.get(1)?, *fields.get(3)?);
            (keep > 0).then_some(Trim { skip, keep })
        })
}

/// The file's `moov` box's contents, found among the top-level boxes
/// wherever it is (before or after the media).
fn moov(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let mut at = 0;
    while at + 8 <= end {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0; 16];
        file.read_exact(&mut header[..8]).ok()?;
        let (mut size, mut body) = (u64::from(be_u32(&header[..4])?), 8);
        if size == 1 {
            file.read_exact(&mut header[8..]).ok()?;
            size = u64::from_be_bytes(header[8..].try_into().ok()?);
            body = 16;
        } else if size == 0 {
            size = end - at;
        }
        let next = at.checked_add(size)?;
        if size < body || next > end {
            return None;
        }
        if &header[4..8] == b"moov" {
            let length = size - body;
            if length > MAX_MOOV {
                return None;
            }
            let mut moov = vec![0; usize::try_from(length).ok()?];
            file.read_exact(&mut moov).ok()?;
            return Some(moov);
        }
        at = next;
    }
    None
}

/// The boxes in `parent`'s contents, each as its type and contents.
fn children(parent: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = parent;
    std::iter::from_fn(move || {
        let size = usize::try_from(be_u32(rest.get(..4)?)?).ok()?;
        let kind: [u8; 4] = rest.get(4..8)?.try_into().ok()?;
        let (body, next) = match size {
            0 => (rest.get(8..)?, &[][..]),
            8.. => (rest.get(8..size)?, rest.get(size..)?),
            _ => return None,
        };
        rest = next;
        Some((kind, body))
    })
}

fn child<'a>(parent: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(parent)
        .find(|(k, _)| k == kind)
        .map(|(_, body)| body)
}

fn be_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// A WAV's Broadcast Wave origination date and time (`bext`), as written:
/// local time, no zone (`2026-11-03 09:40:00`).
pub(super) fn wave_origination(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut header = [0; 12];
    file.read_exact(&mut header).ok()?;
    if !matches!(&header[..4], b"RIFF" | b"RF64") || &header[8..] != b"WAVE" {
        return None;
    }
    // At most 64 chunks are looked through.
    for _ in 0..64 {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk).ok()?;
        let size = u64::from(u32::from_le_bytes(chunk[4..].try_into().ok()?));
        if &chunk[..4] == b"bext" && size >= 338 {
            let mut body = [0; 338];
            file.read_exact(&mut body).ok()?;
            let date = String::from_utf8_lossy(&body[320..330]);
            let time = String::from_utf8_lossy(&body[330..338]);
            return Some(format!("{date} {time}"));
        }
        file.seek(SeekFrom::Current(i64::try_from(size + size % 2).ok()?))
            .ok()?;
    }
    None
}
