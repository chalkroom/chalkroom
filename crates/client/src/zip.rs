//! A zip archive written front to back, for downloading a whole shared folder: files are
//! stored as they arrive (no compression: most of what people share is compressed already,
//! and it keeps one pass and no buffering), each followed by its checksum, and the table of
//! contents comes last. Files of 4 GiB and more, and archives past 4 GiB or 65 535 entries,
//! use the zip64 records. Pure bytes: no browser API here.

const LOCAL: u32 = 0x0403_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
const END: u32 = 0x0605_4b50;
/// Bit 3: sizes and checksum follow the data. Bit 11: names are UTF-8.
const FLAGS_FILE: u16 = 0x0808;
const FLAGS_DIR: u16 = 0x0800;
const MAX32: u64 = 0xFFFF_FFFF;

/// One entry of the archive, kept for the table of contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    name: String,
    dos: (u16, u16),
    offset: u64,
    size: u64,
    crc: u32,
    dir: bool,
    /// Announced as 4 GiB or more when its header was written.
    big: bool,
}

/// What was written so far: where the next byte goes, and the entries to list at the end.
#[derive(Debug, Default)]
pub struct Archive {
    offset: u64,
    entries: Vec<Entry>,
    open: Option<Entry>,
}

impl Archive {
    /// Bytes written so far (every returned block counted).
    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn files(&self) -> usize {
        self.entries.iter().filter(|e| !e.dir).count()
    }

    /// The header of a directory (kept even when empty). `path` without the final slash.
    pub fn directory(&mut self, path: &str, modified_ms: u64) -> Vec<u8> {
        let entry = Entry { name: format!("{path}/"), dos: dos_time(modified_ms), offset: self.offset, size: 0, crc: 0, dir: true, big: false };
        let bytes = local_header(&entry);
        self.offset += bytes.len() as u64;
        self.entries.push(entry);
        bytes
    }

    /// The header of a file of about `size` bytes; its data follows, then `finish_file`.
    pub fn start_file(&mut self, path: &str, size: u64, modified_ms: u64) -> Vec<u8> {
        let entry =
            Entry { name: path.to_string(), dos: dos_time(modified_ms), offset: self.offset, size: 0, crc: 0, dir: false, big: size >= MAX32 };
        let bytes = local_header(&entry);
        self.offset += bytes.len() as u64;
        self.open = Some(entry);
        bytes
    }

    /// The file's data is written (`size` bytes with checksum `crc`): what follows it.
    /// `None` when the file outgrew what its header announced: `abandon_file` instead.
    pub fn finish_file(&mut self, size: u64, crc: u32) -> Option<Vec<u8>> {
        let mut entry = self.open.take()?;
        if size >= MAX32 && !entry.big {
            self.open = Some(entry);
            return None;
        }
        entry.size = size;
        entry.crc = crc;
        let mut out = Vec::with_capacity(24);
        put32(&mut out, DESCRIPTOR);
        put32(&mut out, crc);
        if entry.big {
            put64(&mut out, size);
            put64(&mut out, size);
        } else {
            put32(&mut out, size as u32);
            put32(&mut out, size as u32);
        }
        self.offset += size + out.len() as u64;
        self.entries.push(entry);
        Some(out)
    }

    /// The open file failed midway: the archive goes back to where its header began
    /// (returned: cut the output there).
    pub fn abandon_file(&mut self) -> Option<u64> {
        let entry = self.open.take()?;
        self.offset = entry.offset;
        Some(entry.offset)
    }

    /// The table of contents and the end records: the archive's last bytes.
    pub fn finish(&mut self) -> Vec<u8> {
        self.open = None;
        let mut out = Vec::new();
        for entry in &self.entries {
            let wide_size = entry.big || entry.size >= MAX32;
            let wide_offset = entry.offset >= MAX32;
            let mut extra = Vec::new();
            if wide_size || wide_offset {
                put16(&mut extra, 1);
                put16(&mut extra, if wide_size { 16 } else { 0 } + if wide_offset { 8 } else { 0 });
                if wide_size {
                    put64(&mut extra, entry.size);
                    put64(&mut extra, entry.size);
                }
                if wide_offset {
                    put64(&mut extra, entry.offset);
                }
            }
            put32(&mut out, CENTRAL);
            put16(&mut out, 45);
            put16(&mut out, if extra.is_empty() { 20 } else { 45 });
            put16(&mut out, if entry.dir { FLAGS_DIR } else { FLAGS_FILE });
            put16(&mut out, 0);
            put16(&mut out, entry.dos.0);
            put16(&mut out, entry.dos.1);
            put32(&mut out, entry.crc);
            let size32 = if wide_size { MAX32 as u32 } else { entry.size as u32 };
            put32(&mut out, size32);
            put32(&mut out, size32);
            put16(&mut out, entry.name.len() as u16);
            put16(&mut out, extra.len() as u16);
            put16(&mut out, 0);
            put16(&mut out, 0);
            put16(&mut out, 0);
            put32(&mut out, if entry.dir { 0x10 } else { 0 });
            put32(&mut out, if wide_offset { MAX32 as u32 } else { entry.offset as u32 });
            out.extend_from_slice(entry.name.as_bytes());
            out.extend_from_slice(&extra);
        }
        let (start, size, count) = (self.offset, out.len() as u64, self.entries.len() as u64);
        if start >= MAX32 || size >= MAX32 || count >= 0xFFFF {
            put32(&mut out, END64);
            put64(&mut out, 44);
            put16(&mut out, 45);
            put16(&mut out, 45);
            put32(&mut out, 0);
            put32(&mut out, 0);
            put64(&mut out, count);
            put64(&mut out, count);
            put64(&mut out, size);
            put64(&mut out, start);
            put32(&mut out, LOCATOR64);
            put32(&mut out, 0);
            put64(&mut out, start + size);
            put32(&mut out, 1);
        }
        put32(&mut out, END);
        put16(&mut out, 0);
        put16(&mut out, 0);
        put16(&mut out, count.min(0xFFFF) as u16);
        put16(&mut out, count.min(0xFFFF) as u16);
        put32(&mut out, size.min(MAX32) as u32);
        put32(&mut out, start.min(MAX32) as u32);
        put16(&mut out, 0);
        self.offset += out.len() as u64;
        out
    }
}

/// Whether `path` can be an entry's name: the header holds its length in 16 bits.
pub fn fits(path: &str) -> bool {
    path.len() < 0xFFFF
}

fn local_header(entry: &Entry) -> Vec<u8> {
    let mut out = Vec::with_capacity(50 + entry.name.len());
    put32(&mut out, LOCAL);
    put16(&mut out, if entry.big { 45 } else { 20 });
    put16(&mut out, if entry.dir { FLAGS_DIR } else { FLAGS_FILE });
    put16(&mut out, 0);
    put16(&mut out, entry.dos.0);
    put16(&mut out, entry.dos.1);
    put32(&mut out, 0);
    let unknown = if entry.big { MAX32 as u32 } else { 0 };
    put32(&mut out, unknown);
    put32(&mut out, unknown);
    put16(&mut out, entry.name.len() as u16);
    put16(&mut out, if entry.big { 20 } else { 0 });
    out.extend_from_slice(entry.name.as_bytes());
    if entry.big {
        put16(&mut out, 1);
        put16(&mut out, 16);
        put64(&mut out, 0);
        put64(&mut out, 0);
    }
    out
}

/// MS-DOS `(time, date)` of a moment (ms since 1970, UTC); 1980 at the earliest, which is
/// also what an unknown date (0) becomes.
fn dos_time(ms: u64) -> (u16, u16) {
    let secs = ms / 1000;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    if !(1980..=2107).contains(&year) {
        return (0, (1 << 5) | 1);
    }
    let time = ((rest / 3600) << 11) | ((rest % 3600 / 60) << 5) | (rest % 60 / 2);
    let date = ((year - 1980) << 9) | (month << 5) | day;
    (time as u16, date as u16)
}

fn put16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    fn add(archive: &mut Archive, out: &mut Vec<u8>, path: &str, data: &[u8]) {
        out.extend(archive.start_file(path, data.len() as u64, 1_700_000_000_000));
        out.extend_from_slice(data);
        out.extend(archive.finish_file(data.len() as u64, crc32fast::hash(data)).unwrap());
        assert_eq!(archive.offset(), out.len() as u64);
    }

    /// Read the archive back through its table of contents: `(name, data)` per entry.
    fn read(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
        let end = zip.len() - 22;
        assert_eq!(u32_at(zip, end), END);
        let count = u16_at(zip, end + 10) as usize;
        let (size, mut at) = (u32_at(zip, end + 12) as usize, u32_at(zip, end + 16) as usize);
        assert_eq!(at + size, end);
        let mut found = Vec::new();
        for _ in 0..count {
            assert_eq!(u32_at(zip, at), CENTRAL);
            let (crc, len) = (u32_at(zip, at + 16), u32_at(zip, at + 24) as usize);
            let (name_len, extra_len) = (u16_at(zip, at + 28) as usize, u16_at(zip, at + 30) as usize);
            let local = u32_at(zip, at + 42) as usize;
            let name = String::from_utf8(zip[at + 46..at + 46 + name_len].to_vec()).unwrap();
            assert_eq!(u32_at(zip, local), LOCAL);
            assert_eq!(u16_at(zip, local + 26) as usize, name_len);
            assert_eq!(&zip[local + 30..local + 30 + name_len], name.as_bytes());
            let start = local + 30 + name_len + u16_at(zip, local + 28) as usize;
            let data = zip[start..start + len].to_vec();
            assert_eq!(crc32fast::hash(&data), crc);
            if !name.ends_with('/') {
                assert_eq!(u32_at(zip, start + len), DESCRIPTOR);
                assert_eq!(u32_at(zip, start + len + 4), crc);
                assert_eq!(u32_at(zip, start + len + 8) as usize, len);
            }
            found.push((name, data));
            at += 46 + name_len + extra_len;
        }
        assert_eq!(at, end);
        found
    }

    #[test]
    fn files_and_directories_read_back() {
        let (mut archive, mut out) = (Archive::default(), Vec::new());
        out.extend(archive.directory("docs", 0));
        add(&mut archive, &mut out, "docs/a.txt", b"hello");
        add(&mut archive, &mut out, "docs/sub/ünï.bin", &[7u8; 70_000]);
        add(&mut archive, &mut out, "docs/empty", b"");
        out.extend(archive.finish());
        assert_eq!(archive.offset(), out.len() as u64);
        assert_eq!(archive.files(), 3);
        let found = read(&out);
        assert_eq!(found.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["docs/", "docs/a.txt", "docs/sub/ünï.bin", "docs/empty"]);
        assert_eq!(found[1].1, b"hello");
        assert_eq!(found[2].1.len(), 70_000);
        // For a check with other tools: CHALKROOM_ZIP_OUT=/path cargo test -p client zip
        if let Ok(path) = std::env::var("CHALKROOM_ZIP_OUT") {
            std::fs::write(path, &out).unwrap();
        }
    }

    #[test]
    fn a_failed_file_leaves_no_trace() {
        let (mut archive, mut out) = (Archive::default(), Vec::new());
        add(&mut archive, &mut out, "a", b"one");
        out.extend(archive.start_file("broken", 10, 0));
        out.extend_from_slice(b"half");
        out.truncate(archive.abandon_file().unwrap() as usize);
        add(&mut archive, &mut out, "b", b"two");
        out.extend(archive.finish());
        assert_eq!(read(&out), vec![("a".to_string(), b"one".to_vec()), ("b".to_string(), b"two".to_vec())]);
    }

    #[test]
    fn large_files_and_far_offsets_use_zip64() {
        let mut archive = Archive::default();
        // Nothing is written here: only the records are looked at.
        let header = archive.start_file("big.iso", 5 << 30, 0);
        assert_eq!(u16_at(&header, 4), 45);
        assert_eq!(u32_at(&header, 18), u32::MAX);
        let descriptor = archive.finish_file(5 << 30, 1).unwrap();
        assert_eq!(descriptor.len(), 24);
        let small = archive.start_file("after", 3, 0);
        assert_eq!(u16_at(&small, 4), 20);
        assert_eq!(archive.finish_file(3, 2).unwrap().len(), 16);
        let tail = archive.finish();
        let end = tail.len() - 22;
        assert_eq!(u32_at(&tail, end), END);
        assert_eq!(u32_at(&tail, end + 16), u32::MAX);
        assert_eq!(u32_at(&tail, end - 20), LOCATOR64);
        assert_eq!(u32_at(&tail, end - 76), END64);
        // The second entry's offset is past 4 GiB: in its zip64 field.
        let second = 46 + "big.iso".len() + 20;
        assert_eq!(u32_at(&tail, second), CENTRAL);
        assert_eq!(u32_at(&tail, second + 42), u32::MAX);
        let extra = second + 46 + "after".len();
        assert_eq!((u16_at(&tail, extra), u16_at(&tail, extra + 2)), (1, 8));
        // A file that outgrows a small header can't be finished.
        archive.start_file("grew", 10, 0);
        assert!(archive.finish_file(5 << 30, 0).is_none());
        assert!(archive.abandon_file().is_some());
    }

    #[test]
    fn dates() {
        // 2023-11-14 22:13:20 UTC.
        assert_eq!(dos_time(1_700_000_000_000), ((22 << 11) | (13 << 5) | 10, ((2023 - 1980) << 9) | (11 << 5) | 14));
        assert_eq!(dos_time(0), (0, 33));
        assert_eq!(dos_time(951_782_400_000).1, (20 << 9) | (2 << 5) | 29);
    }
}
