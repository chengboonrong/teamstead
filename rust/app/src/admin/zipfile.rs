// Derived from CPython 3.12.11 (PSF-2.0); see THIRD_PARTY_NOTICES.md.
// Changes: Ported the ZIP reader to Rust for in-memory stored and deflated entries.

//! The reading half of CPython 3.12's `zipfile` over an in-memory archive (`io.BytesIO`).
//!
//! Line references are to `lib/python3.12/zipfile/__init__.py`. `Error::Bad` is `BadZipFile`
//! raised while opening, which the import turns into a 400; every other failure is `Crash`.
use crate::pycompat::text::decimal;

#[derive(Debug, PartialEq)]
pub enum Error {
    Bad(&'static str),
    Crash(&'static str),
}

pub struct Info {
    pub orig_filename: String,
    pub filename: String,
    pub flag_bits: u16,
    pub compress_type: u16,
    pub crc: u32,
    pub compress_size: u64,
    pub file_size: u64,
    header_offset: i128,
    end_offset: i128,
}

impl Info {
    /// `ZipInfo.is_dir` (:583).
    pub fn is_dir(&self) -> bool {
        self.filename.ends_with('/')
    }
}

pub struct ZipFile<'a> {
    data: &'a [u8],
    pub infolist: Vec<Info>,
}

const UTF8_NAME: u16 = 1 << 11;
const ENCRYPTED: u16 = 1 << 0;
const COMPRESSED_PATCH: u16 = 1 << 5;
const STRONG_ENCRYPTION: u16 = 1 << 6;
const MAX_EXTRACT_VERSION: u8 = 63;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;
const MAX_COMMENT: usize = (1 << 16) - 1;
const SIZE_END: usize = 22;
const SIZE_END64: usize = 56;
const SIZE_END64_LOCATOR: usize = 20;
const SIZE_CENTRAL: usize = 46;
const SIZE_LOCAL: usize = 30;
/// `ZipExtFile.MAX_N`, the `max_length` of the one `decompress` call `read()` makes.
const MAX_N: u64 = 1 << 30;

const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn cp437(raw: &[u8]) -> String {
    raw.iter()
        .map(|&b| match b {
            0..=0x7f => char::from(b),
            _ => CP437_HIGH
                .chars()
                .nth(usize::from(b - 0x80))
                .unwrap_or(char::REPLACEMENT_CHARACTER),
        })
        .collect()
}

fn decode_name(raw: &[u8], flags: u16) -> Option<String> {
    if flags & UTF8_NAME != 0 {
        String::from_utf8(raw.to_vec()).ok()
    } else {
        Some(cp437(raw))
    }
}

/// `_sanitize_filename` (:341) on POSIX: cut at the first NUL.
fn sanitize(mut name: String) -> String {
    if let Some(nul) = name.find('\0') {
        name.truncate(nul);
    }
    name
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut word = [0; 8];
    word.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(word)
}

/// `BytesIO.seek(pos, whence)` then `read(n)`: a seek before the start lands at 0.
fn read_at(data: &[u8], pos: i128, n: usize) -> &[u8] {
    let start = usize::try_from(pos.max(0))
        .unwrap_or(usize::MAX)
        .min(data.len());
    &data[start..start.saturating_add(n).min(data.len())]
}

fn from_end(data: &[u8], offset: i128) -> i128 {
    data.len() as i128 + offset
}

struct EndRec {
    zip64: bool,
    size: u64,
    offset: u64,
    location: i128,
}

/// `_EndRecData64` (:238-278).
fn end_rec64(data: &[u8], offset: i128, mut rec: EndRec) -> Result<EndRec, Error> {
    let locator = read_at(
        data,
        from_end(data, offset - SIZE_END64_LOCATOR as i128),
        SIZE_END64_LOCATOR,
    );
    if locator.len() != SIZE_END64_LOCATOR || &locator[..4] != b"PK\x06\x07" {
        return Ok(rec);
    }
    if u32_at(locator, 4) != 0 || u32_at(locator, 16) > 1 {
        return Err(Error::Bad(
            "zipfiles that span multiple disks are not supported",
        ));
    }
    let pos = from_end(data, offset - (SIZE_END64_LOCATOR + SIZE_END64) as i128);
    let end64 = read_at(data, pos, SIZE_END64);
    if end64.len() != SIZE_END64 || &end64[..4] != b"PK\x06\x06" {
        return Ok(rec);
    }
    rec.zip64 = true;
    rec.size = u64_at(end64, 40);
    rec.offset = u64_at(end64, 48);
    Ok(rec)
}

/// `_EndRecData` (:281-339); `Ok(None)` when no record is found.
fn end_rec(data: &[u8]) -> Result<Option<EndRec>, Error> {
    let filesize = data.len() as i128;
    let tail = read_at(data, filesize - SIZE_END as i128, SIZE_END);
    if tail.len() == SIZE_END && &tail[..4] == b"PK\x05\x06" && tail[20..] == [0, 0] {
        let rec = EndRec {
            zip64: false,
            size: u64::from(u32_at(tail, 12)),
            offset: u64::from(u32_at(tail, 16)),
            location: filesize - SIZE_END as i128,
        };
        return end_rec64(data, -(SIZE_END as i128), rec).map(Some);
    }
    let max_comment_start = data.len().saturating_sub(MAX_COMMENT + SIZE_END);
    let window = &data[max_comment_start..];
    let Some(start) = window.windows(4).rposition(|w| w == b"PK\x05\x06") else {
        return Ok(None);
    };
    let rec_data = &window[start..window.len().min(start + SIZE_END)];
    if rec_data.len() != SIZE_END {
        return Ok(None);
    }
    let location = (max_comment_start + start) as i128;
    let rec = EndRec {
        zip64: false,
        size: u64::from(u32_at(rec_data, 12)),
        offset: u64::from(u32_at(rec_data, 16)),
        location,
    };
    end_rec64(data, location - filesize, rec).map(Some)
}

/// `ZipInfo._decodeExtra` (:500-543): zip64 sizes and the Unicode path field.
fn decode_extra(info: &mut Info, mut extra: &[u8], name_crc: u32) -> Result<(), Error> {
    while extra.len() >= 4 {
        let (tp, ln) = (u16_at(extra, 0), usize::from(u16_at(extra, 2)));
        if ln + 4 > extra.len() {
            return Err(Error::Bad("Corrupt extra field"));
        }
        let mut body = &extra[4..ln + 4];
        if tp == 0x0001 {
            let take = |body: &mut &[u8]| {
                if body.len() < 8 {
                    return Err(Error::Bad("Corrupt zip64 extra field"));
                }
                let v = u64_at(body, 0);
                *body = &body[8..];
                Ok(v)
            };
            if info.file_size == 0xFFFF_FFFF_FFFF_FFFF || info.file_size == 0xFFFF_FFFF {
                info.file_size = take(&mut body)?;
            }
            if info.compress_size == 0xFFFF_FFFF {
                info.compress_size = take(&mut body)?;
            }
            if info.header_offset == 0xFFFF_FFFF {
                info.header_offset = i128::from(take(&mut body)?);
            }
        } else if tp == 0x7075 {
            if body.len() < 5 {
                return Err(Error::Bad("Corrupt unicode path extra field (0x7075)"));
            }
            if body[0] == 1 && u32_at(body, 1) == name_crc {
                let name = std::str::from_utf8(&body[5..])
                    .map_err(|_| Error::Bad("Corrupt unicode path extra field (0x7075)"))?;
                if !name.is_empty() {
                    info.filename = sanitize(name.to_owned());
                }
            }
        }
        extra = &extra[ln + 4..];
    }
    Ok(())
}

impl<'a> ZipFile<'a> {
    /// `ZipFile(io.BytesIO(data))`, that is `_RealGetContents` (:1413-1496).
    pub fn open(data: &'a [u8]) -> Result<Self, Error> {
        let rec = end_rec(data)?.ok_or(Error::Bad("File is not a zip file"))?;
        let mut concat = rec.location - i128::from(rec.size) - i128::from(rec.offset);
        if rec.zip64 {
            concat -= (SIZE_END64 + SIZE_END64_LOCATOR) as i128;
        }
        let start_dir = i128::from(rec.offset) + concat;
        if start_dir < 0 {
            return Err(Error::Bad("Bad offset for central directory"));
        }
        let size_cd = usize::try_from(rec.size).unwrap_or(usize::MAX);
        let mut cd = read_at(data, start_dir, size_cd);
        let mut infolist = Vec::new();
        let mut total = 0usize;
        while total < size_cd {
            if cd.len() < SIZE_CENTRAL {
                return Err(Error::Bad("Truncated central directory"));
            }
            let (head, rest) = cd.split_at(SIZE_CENTRAL);
            if &head[..4] != b"PK\x01\x02" {
                return Err(Error::Bad("Bad magic number for central directory"));
            }
            let lens = [u16_at(head, 28), u16_at(head, 30), u16_at(head, 32)].map(usize::from);
            let take = |buf: &mut &'a [u8], n: usize| {
                let (taken, left) = buf.split_at(n.min(buf.len()));
                *buf = left;
                taken
            };
            cd = rest;
            let raw_name = take(&mut cd, lens[0]);
            let flag_bits = u16_at(head, 8);
            let orig_filename =
                decode_name(raw_name, flag_bits).ok_or(Error::Crash("UnicodeDecodeError"))?;
            let extra = take(&mut cd, lens[1]);
            take(&mut cd, lens[2]);
            if head[6] > MAX_EXTRACT_VERSION {
                return Err(Error::Crash("NotImplementedError: zip file version"));
            }
            let mut info = Info {
                filename: sanitize(orig_filename.clone()),
                orig_filename,
                flag_bits,
                compress_type: u16_at(head, 10),
                crc: u32_at(head, 16),
                compress_size: u64::from(u32_at(head, 20)),
                file_size: u64::from(u32_at(head, 24)),
                header_offset: i128::from(u32_at(head, 42)),
                end_offset: 0,
            };
            decode_extra(&mut info, extra, crc32fast::hash(raw_name))?;
            info.header_offset += concat;
            infolist.push(info);
            total += SIZE_CENTRAL + lens.iter().sum::<usize>();
        }
        // Each entry ends where the next one, by header offset, starts (:1492-1496).
        let mut order: Vec<usize> = (0..infolist.len()).collect();
        order.sort_by_key(|&i| infolist[i].header_offset);
        let mut end_offset = start_dir;
        for &i in order.iter().rev() {
            infolist[i].end_offset = end_offset;
            end_offset = infolist[i].header_offset;
        }
        Ok(Self { data, infolist })
    }

    /// `ZipFile.read(info)` (:1568-1683 and `ZipExtFile`, :842-1099).
    pub fn read(&self, info: &Info) -> Result<Vec<u8>, Error> {
        let pos = info.header_offset;
        if pos < 0 {
            return Err(Error::Crash("ValueError: negative seek value"));
        }
        let header = read_at(self.data, pos, SIZE_LOCAL);
        if header.len() != SIZE_LOCAL {
            return Err(Error::Crash("BadZipFile: Truncated file header"));
        }
        if &header[..4] != b"PK\x03\x04" {
            return Err(Error::Crash("BadZipFile: Bad magic number for file header"));
        }
        let (name_len, extra_len) = (
            usize::from(u16_at(header, 26)),
            usize::from(u16_at(header, 28)),
        );
        let name_at = pos + SIZE_LOCAL as i128;
        let fname = read_at(self.data, name_at, name_len);
        if info.flag_bits & (COMPRESSED_PATCH | STRONG_ENCRYPTION) != 0 {
            return Err(Error::Crash("NotImplementedError"));
        }
        let local =
            decode_name(fname, u16_at(header, 6)).ok_or(Error::Crash("UnicodeDecodeError"))?;
        if local != info.orig_filename {
            return Err(Error::Crash(
                "BadZipFile: File name in directory and header differ.",
            ));
        }
        let start = name_at + fname.len() as i128 + extra_len as i128;
        // CPython lets entries share one local file. Each would inflate it again (ADR-160).
        if start + i128::from(info.compress_size) > info.end_offset {
            return Err(Error::Crash(
                "BadZipFile: Overlapped entries (possible zip bomb)",
            ));
        }
        if info.flag_bits & ENCRYPTED != 0 {
            return Err(Error::Crash("RuntimeError: encrypted"));
        }
        let size = usize::try_from(info.compress_size).unwrap_or(usize::MAX);
        let input = read_at(self.data, start, size);
        if info.compress_size > 0 && input.is_empty() {
            return Err(Error::Crash("EOFError"));
        }
        let short = (input.len() as u64) < info.compress_size;
        let (out, complete) = match info.compress_type {
            STORED => (
                input[..input.len().min(cap(info.file_size))].to_vec(),
                !short,
            ),
            DEFLATED => inflate(input, info.file_size, short)?,
            _ => return Err(Error::Crash("NotImplementedError: compression method")),
        };
        // A read that has not reached the end reads again and gets b"": EOFError (:1094).
        if !complete && (out.len() as u64) < info.file_size {
            return Err(Error::Crash("EOFError"));
        }
        if crc32fast::hash(&out) != info.crc {
            return Err(Error::Crash("BadZipFile: Bad CRC-32"));
        }
        Ok(out)
    }
}

fn cap(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// One `decompressobj(-15).decompress(data, MAX_N)` call, then `data[:file_size]`. Returns
/// the kept output and whether the read ended (stream end, output cap, or all input read).
/// Unlike CPython, it stops once the output passes `file_size`, because the import's size
/// limits count the stated sizes (ADR-160).
fn inflate(input: &[u8], file_size: u64, short: bool) -> Result<(Vec<u8>, bool), Error> {
    use flate2::{Decompress, FlushDecompress, Status};
    // flate2 runs on zlib-rs, which rejects every malformed stream as zlib does.
    let mut z = Decompress::new(false);
    let mut kept = Vec::with_capacity(cap(file_size.min(MAX_N)).min(input.len().saturating_mul(4)));
    let mut buf = vec![0u8; 64 * 1024];
    let mut rest = input;
    loop {
        let room = cap(MAX_N - z.total_out()).min(buf.len());
        let (before_in, before_out) = (z.total_in(), z.total_out());
        let status = z
            .decompress(rest, &mut buf[..room], FlushDecompress::None)
            .map_err(|_| Error::Crash("zlib.error"))?;
        let consumed = cap(z.total_in() - before_in);
        let produced = cap(z.total_out() - before_out);
        rest = &rest[consumed..];
        let want = cap(file_size).saturating_sub(kept.len()).min(produced);
        kept.extend_from_slice(&buf[..want]);
        if status == Status::StreamEnd || z.total_out() > file_size || z.total_out() >= MAX_N {
            return Ok((kept, true));
        }
        if consumed == 0 && produced == 0 {
            // All input read without the end of the stream: done unless the file was cut.
            return Ok((kept, !short));
        }
    }
}

/// `PERIOD_ID_RE` (admin_domain.py:36): `\d` is any Unicode decimal digit, the month is ASCII.
pub fn period_ok(period: &str) -> bool {
    let chars: Vec<char> = period.chars().collect();
    chars.len() == 7
        && chars[..4].iter().all(|&c| decimal(c).is_some())
        && chars[4] == '-'
        && matches!((chars[5], chars[6]), ('0', '1'..='9') | ('1', '0'..='2'))
}
