//! Takes the place and the camera out of uploaded pictures and videos.
//! Only a file known to be a picture or a movie is rewritten. What its format lets a reader ignore goes,
//! so a new kind of metadata goes too. Content that is not understood is refused, never destroyed.

use crate::error::{Error, Result};
use axum::http::StatusCode;
use std::collections::{HashMap, HashSet};

pub fn clean(b: Vec<u8>) -> Result<Vec<u8>> {
    let at = |n: usize, s: &[u8]| b.get(n..n + s.len()) == Some(s);
    Ok(match () {
        _ if at(0, b"\xff\xd8") => jpeg(&b),
        _ if at(0, b"\x89PNG\r\n\x1a\n") => return png(&b),
        _ if at(0, b"RIFF") && at(8, b"WEBP") => webp(&b),
        _ if at(0, b"\x1aE\xdf\xa3") => webm(b),
        // MP4, MOV, HEIC and AVIF. Old MOV files start without `ftyp`.
        _ if [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"].iter().any(|k| at(4, *k)) => return boxes(b),
        _ => b,
    })
}

/// A TIFF that holds only the turn of a picture.
fn turned(turn: u8) -> Vec<u8> {
    let mut t = b"MM\x00\x2a\x00\x00\x00\x08\x00\x01\x01\x12\x00\x03\x00\x00\x00\x01\x00".to_vec();
    t.push(turn);
    t.extend([0; 6]);
    t
}

/// The turn an EXIF part asks for, if it is not upright.
fn turn(tiff: &[u8]) -> Option<u8> {
    let tiff = tiff.strip_prefix(b"Exif\0\0").unwrap_or(tiff);
    let big = tiff.starts_with(b"MM");
    let number = |at: usize, n: usize| {
        let p = tiff.get(at..at.checked_add(n)?)?;
        let add = |sum: usize, x: &u8| sum << 8 | usize::from(*x);
        Some(if big { p.iter().fold(0, add) } else { p.iter().rev().fold(0, add) })
    };
    let first = number(4, 4)?;
    (0..number(first, 2)?)
        .map(|k| first + 2 + k * 12)
        .find(|at| number(*at, 2) == Some(0x0112))
        .and_then(|at| number(at + 8, 2))
        .and_then(|t| u8::try_from(t).ok())
        .filter(|t| (2..=8).contains(t))
}

/// Keeps the picture and drops all that follows its end: second shots and the video of a live photo.
fn jpeg(b: &[u8]) -> Vec<u8> {
    let mut out = b[..2].to_vec();
    let mut at = 2;
    while b.get(at) == Some(&0xff) {
        match b.get(at + 1) {
            Some(0xff) => at += 1,
            Some(0xd9) => {
                out.extend([0xff, 0xd9]);
                return out;
            }
            Some(kind @ (0x01 | 0xd0..=0xd7)) => {
                out.extend([0xff, *kind]);
                at += 2;
            }
            _ => {
                let Some(&[_, kind, hi, lo]) = b.get(at..at + 4) else { break };
                let end = at + 2 + usize::from(u16::from_be_bytes([hi, lo]));
                // The length counts its own two bytes, so less than two is a broken file.
                if end < at + 4 || end > b.len() {
                    break;
                }
                let part = &b[at..end];
                let data = &part[4..];
                let shown = match kind {
                    0xe0 => data.starts_with(b"JFIF\0"),
                    0xe2 => data.starts_with(b"ICC_PROFILE\0"),
                    0xee => data.starts_with(b"Adobe"),
                    0xe1..=0xef | 0xfe => false,
                    _ => true,
                };
                if shown {
                    out.extend(part);
                } else if kind == 0xe1
                    && data.starts_with(b"Exif\0\0")
                    && let Some(turn) = turn(data)
                {
                    out.extend(b"\xff\xe1\x00\x22Exif\0\0");
                    out.extend(turned(turn));
                }
                at = end;
                // After a scan header come the pixels, up to the next marker.
                if kind == 0xda {
                    let rest = &b[at..];
                    let marker = |w: &[u8]| w[0] == 0xff && !matches!(w[1], 0x00 | 0xff | 0xd0..=0xd7);
                    let n = rest.windows(2).position(marker).unwrap_or(rest.len());
                    out.extend(&rest[..n]);
                    at += n;
                }
            }
        }
    }
    out.extend(&b[at..]);
    out
}

fn crc(b: &[u8]) -> u32 {
    !b.iter().fold(!0, |c, x| (0..8).fold(c ^ u32::from(*x), |c, _| c >> 1 ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1))))
}

fn png(b: &[u8]) -> Result<Vec<u8>> {
    const SHOWN: &[&[u8]] = &[
        b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"cICP", b"mDCv",
        b"cLLi", b"bKGD", b"hIST", b"pHYs", b"sPLT", b"acTL", b"fcTL", b"fdAT",
        // Without it the pixels of a PNG made for iOS cannot be read.
        b"CgBI",
    ];
    let mut out = b[..8].to_vec();
    let mut at = 8;
    while let Some(head) = b.get(at..at + 8) {
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let (kind, Some(end)) = (&head[4..], (at + 12).checked_add(len).filter(|end| *end <= b.len())) else {
            break;
        };
        if SHOWN.contains(&kind) {
            out.extend(&b[at..end]);
        } else if kind == b"eXIf"
            && let Some(turn) = turn(&b[at + 8..end - 4])
        {
            let chunk = [&b"eXIf"[..], &turned(turn)].concat();
            out.extend((chunk.len() as u32 - 4).to_be_bytes());
            out.extend(&chunk);
            out.extend(crc(&chunk).to_be_bytes());
        } else if kind[0].is_ascii_uppercase() {
            // A capital first letter: the picture cannot be shown without this chunk.
            return Err(dirty());
        }
        at = end;
        if kind == b"IEND" {
            return Ok(out);
        }
    }
    // A cut file holds no whole chunk past this point, and half of one may be metadata.
    Ok(out)
}

fn webp(b: &[u8]) -> Vec<u8> {
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    let mut at = 12;
    let mut rotated = None;
    while let Some(head) = b.get(at..at + 8) {
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let Some(end) = (at + 8).checked_add(len).filter(|end| *end <= b.len()) else { break };
        match &head[..4] {
            b"VP8 " | b"VP8L" | b"VP8X" | b"ALPH" | b"ANIM" | b"ANMF" | b"ICCP" => {
                out.extend(&b[at..end]);
                out.extend(std::iter::repeat_n(0, len % 2));
            }
            b"EXIF" => rotated = turn(&b[at + 8..end]),
            _ => {}
        }
        at = end + len % 2;
    }
    // The flags say what is there: only an extended file has them.
    if out.get(12..16) == Some(b"VP8X") && out.len() > 20 {
        out[20] &= !0x0c;
        if let Some(turn) = rotated {
            out[20] |= 0x08;
            let tiff = turned(turn);
            out.extend(b"EXIF");
            out.extend((tiff.len() as u32).to_le_bytes());
            out.extend(tiff);
        }
    }
    let size = (out.len() as u32 - 8).to_le_bytes();
    out[4..8].copy_from_slice(&size);
    out
}

/// A number of EBML: its length stands in the first bits. Returns it with and without the mark, and the length.
fn vint(b: &[u8], at: usize) -> Option<(u64, u64, usize)> {
    let first = *b.get(at)?;
    let n = first.leading_zeros() as usize + 1;
    let raw = b.get(at..at + n).filter(|_| n <= 8)?.iter().fold(0, |sum, x| sum << 8 | u64::from(*x));
    Some((raw, raw & !(1 << (7 * n)), n))
}

/// Blanks the tags of WebM and MKV, where a place is written. The one that makes a video a sphere stays.
fn webm(mut b: Vec<u8>) -> Vec<u8> {
    const SEGMENT: u64 = 0x1853_8067;
    const SEEK_HEAD: u64 = 0x114d_9b74;
    const SEEK: u64 = 0x4dbb;
    const TAGS: u64 = 0x1254_c367;
    const TAG: u64 = 0x7373;
    const CRC: u64 = 0xbf;
    let holds = |b: &[u8], part: &[u8]| b.windows(part.len()).any(|w| w == part);
    let sphere = holds(&b, b"SPHERICAL");
    let mut at = 0;
    while let Some((id, _, i)) = vint(&b, at) {
        let Some((_, size, s)) = vint(&b, at + i) else { break };
        // The segment is entered: its children follow its head.
        if id == SEGMENT {
            at += i + s;
            continue;
        }
        // All ones is a length nobody wrote down.
        if size == (1 << (7 * s)) - 1 {
            break;
        }
        let Some(end) = usize::try_from(size).ok().and_then(|n| (at + i + s).checked_add(n)).filter(|e| *e <= b.len())
        else {
            break;
        };
        let element = &b[at..end];
        // An entry of the index that points at tags which go.
        let to_tags = !sphere && matches!(id, SEEK_HEAD | SEEK) && holds(element, &(TAGS as u32).to_be_bytes());
        // Tags go whole, as an empty list of them is not allowed, unless one of them stays.
        let kept = matches!(id, TAGS | TAG) && holds(element, b"SPHERICAL");
        if kept && id == TAGS || to_tags && id == SEEK_HEAD {
            at += i + s;
            continue;
        }
        // A checksum of an entered element would not match what is left of it.
        if id == CRC || to_tags || matches!(id, TAGS | TAG) && !kept {
            void(&mut b[at..end]);
        }
        at = end;
    }
    b
}

/// A `Void` element of the same length, so nothing else moves.
fn void(b: &mut [u8]) {
    let len = b.len();
    b.fill(0);
    b[0] = 0xec;
    if len < 9 {
        b[1] = 0x80 | (len - 2) as u8;
    } else {
        b[1..9].copy_from_slice(&((len - 9) as u64 | 1 << 56).to_be_bytes());
    }
}

/// A box of MP4 and its relatives.
#[derive(Clone, Copy)]
struct Atom {
    kind: [u8; 4],
    at: usize,
    body: usize,
    end: usize,
}

fn atoms(b: &[u8], mut at: usize, to: usize) -> Vec<Atom> {
    let mut found = Vec::new();
    while let Some(head) = b.get(at..at + 8).filter(|_| at + 8 <= to) {
        let kind = [head[4], head[5], head[6], head[7]];
        let (mut size, mut body) = (number(b, at, 4), at + 8);
        if size == 1 {
            (size, body) = (number(b, at + 8, 8), at + 16);
        } else if size == 0 {
            size = to - at;
        }
        let Some(end) = at.checked_add(size).filter(|end| *end >= body && *end <= to) else { break };
        found.push(Atom { kind, at, body, end });
        at = end;
    }
    found
}

/// A big-endian number, or zero past the end.
fn number(b: &[u8], at: usize, n: usize) -> usize {
    let bytes = at.checked_add(n).and_then(|end| b.get(at..end)).unwrap_or_default();
    bytes.iter().fold(0, |sum, x| sum << 8 | usize::from(*x))
}

fn child(b: &[u8], a: Atom, kind: &[u8; 4]) -> Option<Atom> {
    atoms(b, a.body, a.end).into_iter().find(|c| &c.kind == kind)
}

/// Turns a box into free space: the same length, so no offset in the file changes.
fn blank(b: &mut [u8], a: Atom) {
    b[a.at + 4..a.at + 8].copy_from_slice(b"free");
    b[a.body..a.end].fill(0);
}

fn dirty() -> Error {
    let problem = "the place and camera cannot be taken out of this file, save it as JPEG or a plain MP4";
    Error::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "metadata", problem)
}

fn boxes(mut b: Vec<u8>) -> Result<Vec<u8>> {
    const FILE: &[&[u8]] = &[b"ftyp", b"styp", b"mdat", b"moof", b"mfra", b"sidx", b"ssix", b"prft", b"pdin"];
    const MOVIE: &[&[u8]] = &[b"mvhd", b"mvex", b"iods", b"pssh", b"cmov", b"rmra", b"prfl", b"clip", b"ctab"];
    let top = atoms(&b, 0, b.len());
    if !viewable(&b, &top) {
        return Ok(b);
    }
    let mut dropped = HashSet::new();
    for a in &top {
        match &a.kind {
            b"moov" => {
                for c in atoms(&b, a.body, a.end) {
                    if &c.kind == b"trak" {
                        dropped.extend(track(&mut b, c)?);
                    } else if !MOVIE.contains(&&c.kind[..]) {
                        blank(&mut b, c);
                    }
                }
            }
            b"meta" => still(&mut b, *a)?,
            // The video of a live photo, vendor blocks and free space among them.
            kind if !FILE.contains(&&kind[..]) => blank(&mut b, *a),
            _ => {}
        }
    }
    // What follows the last box is a trailer of the camera. A cut `mdat` is the video itself.
    if let Some(end) = top.last().map(|a| a.end).filter(|end| b.get(end + 4..end + 8) != Some(b"mdat")) {
        b[end..].fill(0);
    }
    // The samples of a fragmented file stand in the fragments, which are not rewritten.
    for moof in top.iter().filter(|a| &a.kind == b"moof") {
        for traf in atoms(&b, moof.body, moof.end).into_iter().filter(|a| &a.kind == b"traf") {
            if child(&b, traf, b"tfhd").is_some_and(|h| dropped.contains(&number(&b, h.body + 4, 4))) {
                return Err(dirty());
            }
        }
    }
    Ok(b)
}

/// Whether this is a movie or a HEIF picture. Other files are built of boxes too, and camera raw keeps
/// in its boxes what it takes to open it.
fn viewable(b: &[u8], top: &[Atom]) -> bool {
    // Canon and Blackmagic raw.
    let raw = |trak: &Atom| {
        let table = child(b, *trak, b"mdia").and_then(|a| child(b, a, b"minf")).and_then(|a| child(b, a, b"stbl"));
        table.and_then(|a| child(b, a, b"stsd")).is_some_and(|a| b.get(a.body + 12..a.body + 14) == Some(b"br"))
    };
    b.get(4..12) != Some(b"ftypcrx ")
        && top.iter().any(|a| match &a.kind {
            b"moov" => {
                let inside = atoms(b, a.body, a.end);
                inside.iter().any(|c| matches!(&c.kind, b"mvhd" | b"cmov" | b"rmra"))
                    && !inside.iter().any(|c| &c.kind == b"trak" && raw(c))
            }
            b"meta" => items(b, *a).iter().any(|c| &c.kind == b"iinf"),
            _ => false,
        })
}

/// Keeps the tracks a player shows. One of data, such as the place of each frame, is blanked with its
/// samples and its id is returned. Any other is refused: it may be content.
fn track(b: &mut [u8], trak: Atom) -> Result<Option<usize>> {
    let Some(mdia) = child(b, trak, b"mdia") else { return Ok(None) };
    let Some(handler) = child(b, mdia, b"hdlr").and_then(|h| b.get(h.body + 8..h.body + 12)) else { return Ok(None) };
    const PLAYED: &[&[u8]] =
        &[b"vide", b"soun", b"text", b"subt", b"sbtl", b"clcp", b"hint", b"tmcd", b"pict", b"auxv", b"odsm", b"sdsm"];
    // Timed metadata, camera motion and the repair data of GoPro.
    const DATA: &[&[u8]] = &[b"meta", b"camm", b"fdsc"];
    if PLAYED.contains(&handler) {
        // The one `uuid` a player needs: it says that a video is a sphere.
        const SPHERICAL: &[u8] = b"\xff\xcc\x82\x63\xf8\x55\x4a\x93\x88\x14\x58\x7a\x02\x52\x1f\xdd";
        for c in atoms(b, trak.body, trak.end) {
            let sphere = &c.kind == b"uuid" && b[c.body..c.end].starts_with(SPHERICAL);
            if matches!(&c.kind, b"udta" | b"meta" | b"uuid") && !sphere {
                blank(b, c);
            }
        }
        return Ok(None);
    }
    if !DATA.contains(&handler) {
        return Err(dirty());
    }
    let id = child(b, trak, b"tkhd").map(|h| number(b, h.body + if b.get(h.body) == Some(&1) { 20 } else { 12 }, 4));
    if let Some(minf) = child(b, mdia, b"minf") {
        // Offsets of samples that stand in another file would wipe the wrong bytes of this one.
        if elsewhere(b, minf) {
            return Err(dirty());
        }
        if let Some(table) = child(b, minf, b"stbl") {
            wipe(b, table)?;
        }
    }
    blank(b, trak);
    Ok(id)
}

/// Whether a track names samples that are not in this file.
fn elsewhere(b: &[u8], minf: Atom) -> bool {
    let Some(names) = child(b, minf, b"dinf").and_then(|d| child(b, d, b"dref")) else { return false };
    // A version, flags and a count come first, and the lowest flag of an entry says "in this file".
    atoms(b, (names.body + 8).min(names.end), names.end).iter().any(|e| number(b, e.body, 4) & 1 == 0)
}

/// Zeroes every sample the table of a track names.
fn wipe(b: &mut [u8], table: Atom) -> Result<()> {
    // Compact sizes are not read, and no camera writes them.
    if child(b, table, b"stz2").is_some() {
        return Err(dirty());
    }
    let (Some(sizes), Some(map)) = (child(b, table, b"stsz"), child(b, table, b"stsc")) else { return Ok(()) };
    let (offsets, wide) = match (child(b, table, b"stco"), child(b, table, b"co64")) {
        (Some(a), _) => (a, 4),
        (_, Some(a)) => (a, 8),
        _ => return Ok(()),
    };
    let same = number(b, sizes.body + 4, 4);
    let count = number(b, sizes.body + 8, 4).min(b.len());
    let chunks = number(b, offsets.body + 4, 4).min((offsets.end - offsets.body) / wide);
    let runs: Vec<(usize, usize)> = (0..number(b, map.body + 4, 4).min((map.end - map.body) / 12))
        .map(|k| (number(b, map.body + 8 + k * 12, 4), number(b, map.body + 12 + k * 12, 4)))
        .collect();
    let (mut sample, mut run) = (0, 0);
    // Samples that name the same bytes over and over would cost the file times their count.
    let mut left = b.len();
    for chunk in 0..chunks {
        while runs.get(run + 1).is_some_and(|next| next.0 <= chunk + 1) {
            run += 1;
        }
        let mut at = number(b, offsets.body + 8 + chunk * wide, wide);
        for _ in 0..runs.get(run).map_or(0, |r| r.1) {
            if sample == count {
                return Ok(());
            }
            let size = if same > 0 { same } else { number(b, sizes.body + 12 + sample * 4, 4) };
            let end = at.saturating_add(size).min(b.len());
            left = left.checked_sub(end - at.min(end)).ok_or_else(dirty)?;
            b[at.min(end)..end].fill(0);
            at = end;
            sample += 1;
        }
    }
    Ok(())
}

/// The boxes of a `meta` box: its version and flags are there in HEIF and missing in QuickTime.
fn items(b: &[u8], meta: Atom) -> Vec<Atom> {
    let skip = if number(b, meta.body, 4) == 0 { 4 } else { 0 };
    atoms(b, (meta.body + skip).min(meta.end), meta.end)
}

/// The `meta` box of a HEIC or AVIF picture holds the picture itself, so only its EXIF and XMP items are zeroed.
/// Any other `meta` box is metadata alone.
fn still(b: &mut [u8], meta: Atom) -> Result<()> {
    let inside = items(b, meta);
    let find = |kind: &[u8; 4]| inside.iter().find(|a| &a.kind == kind).copied();
    let Some(info) = find(b"iinf") else {
        blank(b, meta);
        return Ok(());
    };
    let first = info.body + if b.get(info.body) == Some(&0) { 6 } else { 8 };
    // An id, and whether it is EXIF.
    let secret: HashMap<usize, bool> = atoms(b, first.min(info.end), info.end)
        .into_iter()
        .filter_map(|e| {
            let (id, kind) = match b.get(e.body)? {
                2 => (number(b, e.body + 4, 2), e.body + 8),
                3 => (number(b, e.body + 4, 4), e.body + 10),
                _ => return None,
            };
            let kind = b.get(kind..kind + 4)?;
            matches!(kind, b"Exif" | b"mime" | b"uri ").then_some((id, kind == b"Exif"))
        })
        .collect();
    if secret.is_empty() {
        return Ok(());
    }
    let places = find(b"iloc").ok_or_else(dirty)?;
    let inner = find(b"idat");
    let version = number(b, places.body, 1);
    let sizes = number(b, places.body + 4, 2);
    let (offset, length, base) = (sizes >> 12, sizes >> 8 & 15, sizes >> 4 & 15);
    let index = if version > 0 { sizes & 15 } else { 0 };
    let wide = if version < 2 { 2 } else { 4 };
    let mut at = places.body + 6 + wide;
    let mut next = |b: &[u8], n: usize| {
        if at + n > places.end {
            return Err(dirty());
        }
        at += n;
        Ok(number(b, at - n, n))
    };
    let mut found = HashSet::new();
    let mut left = b.len();
    for _ in 0..number(b, places.body + 6, wide) {
        let id = next(b, wide)?;
        let method = if version > 0 { next(b, 2)? & 15 } else { 0 };
        let elsewhere = next(b, 2)? != 0;
        let from = next(b, base)?;
        let exif = secret.get(&id).copied();
        for part in 0..next(b, 2)? {
            next(b, index)?;
            let (start, len) = (next(b, offset)?, next(b, length)?);
            let Some(exif) = exif.filter(|_| !elsewhere) else { continue };
            let origin = match (method, inner) {
                (0, _) => 0,
                (1, Some(a)) => a.body,
                _ => return Err(dirty()),
            };
            let start = origin.saturating_add(from).saturating_add(start);
            let end = start.saturating_add(len);
            if len == 0 || end > b.len() {
                return Err(dirty());
            }
            left = left.checked_sub(len).ok_or_else(dirty)?;
            // Readers warn about a part of zeroes, so the first one becomes an empty EXIF or XMP.
            let (fill, empty): (u8, &[u8]) = if exif {
                (0, b"\0\0\0\0MM\x00\x2a\x00\x00\x00\x08\0\0\0\0\0\0")
            } else {
                (b' ', b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>")
            };
            b[start..end].fill(fill);
            if part == 0 && len >= empty.len() {
                b[start..start + empty.len()].copy_from_slice(empty);
            }
        }
        found.extend(exif.map(|_| id));
    }
    if found.len() < secret.len() {
        return Err(dirty());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: &[u8] = b"+52.5208+013.4049";

    fn has(b: &[u8], part: &[u8]) -> bool {
        b.windows(part.len()).any(|w| w == part)
    }

    fn cleaned(b: &[u8]) -> Vec<u8> {
        clean(b.to_vec()).unwrap()
    }

    /// An EXIF TIFF that asks for a turn and names a place.
    fn exif() -> Vec<u8> {
        let mut t = b"MM\x00\x2a\x00\x00\x00\x08\x00\x02".to_vec();
        t.extend(b"\x01\x12\x00\x03\x00\x00\x00\x01\x00\x06\x00\x00");
        t.extend(b"\x88\x25\x00\x04\x00\x00\x00\x01");
        t.extend(PLACE);
        t
    }

    fn segment(kind: u8, data: &[u8]) -> Vec<u8> {
        [&[0xff, kind][..], &(data.len() as u16 + 2).to_be_bytes(), data].concat()
    }

    fn jpg() -> Vec<u8> {
        let mut b = b"\xff\xd8".to_vec();
        b.extend(segment(0xe0, b"JFIF\0 head"));
        b.extend(segment(0xe1, &[b"Exif\0\0".to_vec(), exif()].concat()));
        b.extend(segment(0xe1, &[&b"http://ns.adobe.com/xap/1.0/\0"[..], PLACE].concat()));
        b.extend(segment(0xfe, PLACE));
        b.extend(segment(0xda, b""));
        b.extend(b"pix\xff\x00els\xff\xd9");
        b.extend([&b"\xff\xd8 a second shot and a video "[..], PLACE].concat());
        b
    }

    fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
        let named = [kind, data].concat();
        [&(data.len() as u32).to_be_bytes()[..], &named, &crc(&named).to_be_bytes()].concat()
    }

    fn png_file() -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.extend(chunk(b"IHDR", &[0; 13]));
        b.extend(chunk(b"eXIf", &exif()));
        b.extend(chunk(b"iTXt", PLACE));
        b.extend(chunk(b"tEXt", b"Model\0Pixel 9"));
        b.extend(chunk(b"IDAT", b"pixels"));
        b.extend(chunk(b"IEND", b""));
        b.extend(PLACE);
        b
    }

    fn riff(kind: &[u8], data: &[u8]) -> Vec<u8> {
        [kind, &(data.len() as u32).to_le_bytes(), data, &vec![0; data.len() % 2]].concat()
    }

    fn webp_file() -> Vec<u8> {
        let mut b = b"WEBP".to_vec();
        b.extend(riff(b"VP8X", &[0x0c, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        b.extend(riff(b"VP8 ", b"pixels!"));
        b.extend(riff(b"EXIF", &exif()));
        b.extend(riff(b"XMP ", PLACE));
        riff(b"RIFF", &b)
    }

    fn atom(kind: &[u8], parts: &[&[u8]]) -> Vec<u8> {
        let body = parts.concat();
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, &body].concat()
    }

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    fn track_of(handler: &[u8], id: u32, at: usize, size: usize) -> Vec<u8> {
        let tkhd = atom(b"tkhd", &[&words(&[0, 0, 0, id])]);
        let hdlr = atom(b"hdlr", &[&words(&[0, 0]), handler, &words(&[0, 0, 0])]);
        let stbl = [
            atom(b"stsc", &[&words(&[0, 1, 1, 1, 1])]),
            atom(b"stsz", &[&words(&[0, 0, 1, size as u32])]),
            atom(b"stco", &[&words(&[0, 1, at as u32])]),
        ];
        let minf = atom(b"minf", &[&atom(b"stbl", &[&stbl.concat()])]);
        atom(b"trak", &[&tkhd, &atom(b"mdia", &[&hdlr, &minf])])
    }

    /// A movie with a place in its user data, in its keys and in a track of its own.
    fn mp4() -> Vec<u8> {
        let ftyp = atom(b"ftyp", &[b"isom\0\0\0\0"]);
        let mdat = atom(b"mdat", &[b"FRAMES", PLACE]);
        let frames = ftyp.len() + 8;
        let moov = atom(
            b"moov",
            &[
                &atom(b"mvhd", &[&words(&[0; 25])]),
                &atom(b"udta", &[&atom(b"\xa9xyz", &[PLACE])]),
                &atom(b"meta", &[&words(&[0]), &atom(b"keys", &[PLACE])]),
                &track_of(b"vide", 1, frames, 6),
                &track_of(b"meta", 2, frames + 6, PLACE.len()),
            ],
        );
        [ftyp, mdat, moov, atom(b"uuid", &[PLACE])].concat()
    }

    /// A HEIC picture: its EXIF and XMP are items beside the image.
    fn heic() -> Vec<u8> {
        let ftyp = atom(b"ftyp", &[b"heic\0\0\0\0"]);
        let secret = [exif(), PLACE.to_vec()].concat();
        let mdat = atom(b"mdat", &[b"PIXELS", &secret]);
        let start = (ftyp.len() + 8) as u32;
        let infe = |id: u16, kind: &[u8]| atom(b"infe", &[&[2, 0, 0, 0], &id.to_be_bytes(), &[0, 0], kind, b"\0"]);
        let iinf = atom(b"iinf", &[&words(&[0]), &[0, 3], &infe(1, b"hvc1"), &infe(2, b"Exif"), &infe(3, b"mime")]);
        let item = |id: u16, from: u32, len: usize| {
            [&id.to_be_bytes()[..], &[0, 0, 0, 1], &words(&[from, len as u32])].concat()
        };
        let iloc = atom(
            b"iloc",
            &[
                &words(&[0]),
                &[0x44, 0, 0, 3],
                &item(1, start, 6),
                &item(2, start + 6, exif().len()),
                &item(3, start + 6 + exif().len() as u32, PLACE.len()),
            ],
        );
        [ftyp, mdat, atom(b"meta", &[&words(&[0]), &iinf, &iloc])].concat()
    }

    fn element(id: &[u8], data: &[u8]) -> Vec<u8> {
        [id, &(data.len() as u64 | 1 << 56).to_be_bytes(), data].concat()
    }

    fn mkv() -> Vec<u8> {
        let head = element(b"\x1a\x45\xdf\xa3", b"webm");
        let tag = element(b"\x73\x73", &[&b"LOCATION "[..], PLACE].concat());
        let sphere = element(b"\x73\x73", b"SPHERICAL-VIDEO");
        let tags = element(b"\x12\x54\xc3\x67", &[element(b"\xbf", b"sums"), tag, sphere].concat());
        let segment = element(b"\x18\x53\x80\x67", &[tags, element(b"\x1f\x43\xb6\x75", b"FRAMES")].concat());
        [head, segment].concat()
    }

    #[test]
    fn the_place_goes_from_every_format() {
        for (name, file, picture) in [
            ("jpeg", jpg(), &b"pix\xff\x00els\xff\xd9"[..]),
            ("png", png_file(), b"pixels"),
            ("webp", webp_file(), b"pixels!"),
            ("mp4", mp4(), b"FRAMES"),
            ("heic", heic(), b"PIXELS"),
            ("webm", mkv(), b"FRAMES"),
        ] {
            let out = cleaned(&file);
            assert!(has(&file, PLACE), "{name}");
            assert!(!has(&out, PLACE) && !has(&out, b"Pixel 9"), "{name}");
            assert!(has(&out, picture), "{name}");
            assert_eq!(name == "webm", has(&out, b"SPHERICAL"), "{name}");
            assert_eq!(cleaned(&out), out, "{name}");
        }
        // Where an offset may point, nothing moves.
        for file in [mp4(), heic(), mkv()] {
            assert_eq!(cleaned(&file).len(), file.len());
        }
    }

    #[test]
    fn what_a_camera_adds_around_the_picture_goes() {
        let video = atom(b"mpvd", &[&mp4()]);
        let free = atom(b"free", &[PLACE]);
        let file = [heic(), video, free, b"\0\0\x40\x00SEFT".to_vec(), PLACE.to_vec()].concat();
        let out = cleaned(&file);
        assert!(!has(&out, PLACE) && has(&out, b"PIXELS"));
        assert_eq!(out.len(), file.len());
        // A video cut short keeps its frames.
        let cut = [mp4(), b"\0\0\x40\x00mdatFRAMES".to_vec()].concat();
        assert!(cleaned(&cut).ends_with(b"\0\0\x40\x00mdatFRAMES"));
    }

    #[test]
    fn only_a_picture_or_a_movie_is_rewritten() {
        let movie = |brand: &[u8], inside: &[u8]| {
            [atom(b"ftyp", &[brand]), atom(b"moov", &[&atom(b"mvhd", &[]), inside])].concat()
        };
        let stsd = atom(b"stsd", &[&words(&[0, 1, 16]), b"brhq"]);
        let raw = atom(b"trak", &[&atom(b"mdia", &[&atom(b"minf", &[&atom(b"stbl", &[&stsd])])])]);
        for file in [
            b"The free plan".to_vec(),
            // An XDR string: a length, then text that reads as a box and what follows it.
            b"\0\0\0\x08freeform".to_vec(),
            movie(b"crx ", &atom(b"uuid", &[PLACE])),
            movie(b"qt  ", &[raw, atom(b"meta", &[PLACE])].concat()),
            // A movie that only names another one, and a sphere.
            movie(b"qt  ", &atom(b"rmra", &[b"elsewhere"])),
        ] {
            assert_eq!(cleaned(&file), file);
        }
        let uuid = b"\xff\xcc\x82\x63\xf8\x55\x4a\x93\x88\x14\x58\x7a\x02\x52\x1f\xdd";
        let hdlr = atom(b"hdlr", &[&words(&[0, 0]), b"vide"]);
        let trak = |u: &[u8]| atom(b"trak", &[&atom(b"mdia", &[&hdlr]), &atom(b"uuid", &[u, b"equirectangular"])]);
        let sphere = movie(b"isom", &trak(uuid));
        assert_eq!(cleaned(&sphere), sphere);
        assert!(!has(&cleaned(&movie(b"isom", &trak(&[0; 16]))), b"equirectangular"));
    }

    #[test]
    fn tags_go_whole_with_their_entry_in_the_index() {
        let seek = |to: &[u8]| element(b"\x4d\xbb", &element(b"\x53\xab", to));
        let index = [element(b"\xbf", b"sums"), seek(b"\x16\x54\xae\x6b"), seek(b"\x12\x54\xc3\x67")].concat();
        let tags = element(b"\x12\x54\xc3\x67", &element(b"\x73\x73", PLACE));
        let file = [
            element(b"\x1a\x45\xdf\xa3", b"webm"),
            element(b"\x18\x53\x80\x67", &[element(b"\x11\x4d\x9b\x74", &index), tags].concat()),
        ]
        .concat();
        let out = cleaned(&file);
        assert!(!has(&out, PLACE) && !has(&out, b"\x12\x54\xc3\x67") && !has(&out, b"sums"));
        assert!(has(&out, b"\x16\x54\xae\x6b"));
        assert_eq!(out.len(), file.len());
    }

    #[test]
    fn content_that_is_not_understood_is_refused_not_destroyed() {
        let refused = |file: Vec<u8>| clean(file).unwrap_err().status == StatusCode::UNSUPPORTED_MEDIA_TYPE;
        let movie = |handler: &[u8], flag: u32| {
            let hdlr = atom(b"hdlr", &[&words(&[0, 0]), handler]);
            let dref = atom(b"dref", &[&words(&[0, 1]), &atom(b"url ", &[&words(&[flag])])]);
            let minf = atom(b"minf", &[&atom(b"dinf", &[&dref])]);
            let trak = atom(b"trak", &[&atom(b"mdia", &[&hdlr, &minf])]);
            [atom(b"ftyp", &[b"qt  "]), atom(b"moov", &[&atom(b"mvhd", &[]), &trak])].concat()
        };
        assert!(clean(movie(b"meta", 1)).is_ok());
        // Samples in another file, and a track of music.
        assert!(refused(movie(b"meta", 0)));
        assert!(refused(movie(b"musi", 1)));
        assert_eq!(cleaned(&movie(b"vide", 0)), movie(b"vide", 0));

        let png = |kind: &[u8]| {
            let head = b"\x89PNG\r\n\x1a\n".to_vec();
            [head, chunk(kind, b"ios!"), chunk(b"IHDR", &[0; 13]), chunk(b"IEND", b"")].concat()
        };
        assert_eq!(cleaned(&png(b"CgBI")), png(b"CgBI"));
        assert!(refused(png(b"ZzZz")));
    }

    #[test]
    fn a_table_that_names_the_same_bytes_again_is_refused() {
        let stbl = [
            atom(b"stsc", &[&words(&[0, 1, 1, 1, 1])]),
            atom(b"stsz", &[&words(&[0, 40, 9])]),
            atom(b"stco", &[&words(&[0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0])]),
        ];
        let minf = atom(b"minf", &[&atom(b"stbl", &[&stbl.concat()])]);
        let hdlr = atom(b"hdlr", &[&words(&[0, 0]), b"meta"]);
        let trak = atom(b"trak", &[&atom(b"mdia", &[&hdlr, &minf])]);
        let moov = atom(b"moov", &[&atom(b"mvhd", &[]), &trak]);
        assert!(clean([atom(b"ftyp", &[b"isom"]), moov].concat()).is_err());
    }

    #[test]
    fn the_turn_of_a_picture_stays() {
        let out = cleaned(&jpg());
        let at = out.windows(6).position(|w| w == b"Exif\0\0").unwrap();
        assert_eq!(turn(&out[at..]), Some(6));
        assert!(has(&out, b"JFIF"));

        let out = cleaned(&png_file());
        assert!(has(&out, &chunk(b"eXIf", &turned(6))));

        let out = cleaned(&webp_file());
        assert!(has(&out, &riff(b"EXIF", &turned(6))));
        assert_eq!(out[20], 0x08);
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize, out.len() - 8);
        assert_eq!(crc(b"IEND"), 0xae42_6082);
    }

    #[test]
    fn a_data_track_in_fragments_is_refused() {
        let fragment = |track: u32| {
            let moof = atom(b"moof", &[&atom(b"traf", &[&atom(b"tfhd", &[&words(&[0, track])])])]);
            [mp4(), moof].concat()
        };
        assert!(clean(fragment(1)).is_ok());
        assert_eq!(clean(fragment(2)).unwrap_err().status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[test]
    fn a_broken_file_never_stops_the_server() {
        for file in [jpg(), png_file(), webp_file(), mp4(), heic(), mkv()] {
            for n in 0..file.len() {
                let _ = clean(file[..n].to_vec());
                for byte in [0, 1, 0x7f, 0xff] {
                    let mut broken = file.clone();
                    broken[n] = byte;
                    let _ = clean(broken);
                }
            }
        }
    }
}
