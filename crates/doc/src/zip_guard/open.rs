use lantern_zip::{Archive, Limits};

const MAX_ENTRIES: u64 = 20_000;
const MAX_TOTAL: u64 = 512 << 20;
const MAX_DIRECTORY: usize = 16 << 20;
const MAX_RATIO: u64 = 200;
// Small XML parts can legitimately be highly repetitive.
const RATIO_FLOOR: u64 = 1 << 20;
const INVALID: &str = "invalid ZIP directory";

pub enum DocumentZipError {
    Limit(&'static str),
    Invalid(String),
}

/// Admit a document ZIP before any part reaches a format parser. The metadata pass
/// allocates nothing and rejects oversized entries before the archive reader inflates them.
/// Inspect one part at a time, including XML whose relationship target has an unusual suffix.
pub fn check_document(
    bytes: &[u8], xml_limit: u64, mut inspect: impl FnMut(&str, &[u8]) -> Result<(), &'static str>,
) -> Result<(), DocumentZipError> {
    super::check(bytes, MAX_ENTRIES).map_err(DocumentZipError::Invalid)?;
    check_sizes(bytes).map_err(DocumentZipError::Limit)?;
    let mut archive = Archive::open(bytes, Limits { max_entries: MAX_ENTRIES, max_total_bytes: MAX_TOTAL })
        .map_err(|e| DocumentZipError::Invalid(e.to_string()))?;
    let names: Vec<_> = archive.names().map(|name| name.into_owned()).collect();
    for name in names {
        let size = archive.declared_size(&name).ok_or(DocumentZipError::Limit(INVALID))?;
        if size == 0 {
            continue;
        }
        if size > xml_limit
            && name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("xml") || ext.eq_ignore_ascii_case("rels"))
        {
            return Err(DocumentZipError::Limit("XML part exceeds the document size limit"));
        }
        // Cap actual output at the declared size even if the compressed stream disagrees.
        if let Some(part) = archive.read(&name, size).map_err(|e| DocumentZipError::Invalid(e.to_string()))? {
            if part.len() as u64 != size {
                return Err(DocumentZipError::Invalid("ZIP member length disagrees with its directory entry".into()));
            }
            inspect(&name, &part).map_err(DocumentZipError::Limit)?;
        }
    }
    Ok(())
}

fn check_sizes(bytes: &[u8]) -> Result<(), &'static str> {
    let (directory, count) = directory(bytes).ok_or(INVALID)?;
    if count > MAX_ENTRIES || directory.len() > MAX_DIRECTORY {
        return Err("ZIP directory exceeds the document open limit");
    }
    let mut records = directory;
    let mut total = 0u64;
    for _ in 0..count {
        if !records.starts_with(b"PK\x01\x02") {
            return Err(INVALID);
        }
        let name_len = usize::from(word(records, 28).ok_or(INVALID)?);
        let extra_len = usize::from(word(records, 30).ok_or(INVALID)?);
        let comment_len = usize::from(word(records, 32).ok_or(INVALID)?);
        let extra_start = 46 + name_len;
        let extra_end = extra_start + extra_len;
        let extra = records.get(extra_start..extra_end).ok_or(INVALID)?;
        let (packed, unpacked) = member_sizes(records, extra).ok_or(INVALID)?;
        if packed > bytes.len() as u64 {
            return Err(INVALID);
        }
        if unpacked > packed.saturating_mul(MAX_RATIO).max(RATIO_FLOOR) {
            return Err("ZIP member exceeds the document compression ratio limit");
        }
        total = total.saturating_add(unpacked);
        if total > MAX_TOTAL {
            return Err("expanded ZIP contents exceed the 512 MiB document limit");
        }
        records = records.get(extra_end + comment_len..).ok_or(INVALID)?;
    }
    if !records.is_empty() {
        return Err(INVALID);
    }
    Ok(())
}

fn directory(bytes: &[u8]) -> Option<(&[u8], u64)> {
    let start = bytes.len().saturating_sub(22 + usize::from(u16::MAX));
    let end = (start..bytes.len().checked_sub(21)?).rev().find(|&at| {
        bytes[at..].starts_with(b"PK\x05\x06") && word(bytes, at + 20).is_some_and(|n| at + 22 + usize::from(n) == bytes.len())
    })?;
    let eocd = &bytes[end..];
    let disk_count = word(eocd, 8)?;
    let count = word(eocd, 10)?;
    let size = dword(eocd, 12)?;
    let offset = dword(eocd, 16)?;
    if dword(eocd, 4)? != 0 || disk_count != count {
        return None;
    }
    if let Some(locator_at) = end.checked_sub(20)
        && bytes[locator_at..end].starts_with(b"PK\x06\x07")
    {
        let locator = &bytes[locator_at..end];
        let zip64_at = usize::try_from(qword(locator, 8)?).ok()?;
        let zip64 = bytes.get(zip64_at..locator_at)?;
        let count = qword(zip64, 32)?;
        if !zip64.starts_with(b"PK\x06\x06")
            || qword(zip64, 4)?.checked_add(12)? != zip64.len() as u64
            || dword(locator, 4)? != 0
            || dword(locator, 16)? != 1
            || qword(zip64, 16)? != 0
            || qword(zip64, 24)? != count
        {
            return None;
        }
        let offset = usize::try_from(qword(zip64, 48)?).ok()?;
        let size = usize::try_from(qword(zip64, 40)?).ok()?;
        return (offset.checked_add(size)? == zip64_at).then(|| (&bytes[offset..zip64_at], count));
    }
    let offset = usize::try_from(offset).ok()?;
    let size = usize::try_from(size).ok()?;
    (offset.checked_add(size)? == end).then(|| (&bytes[offset..end], u64::from(count)))
}

fn member_sizes(record: &[u8], mut extra: &[u8]) -> Option<(u64, u64)> {
    let packed = dword(record, 20)?;
    let unpacked = dword(record, 24)?;
    let mut sizes = None;
    while !extra.is_empty() {
        let tag = word(extra, 0)?;
        let len = usize::from(word(extra, 2)?);
        let field = extra.get(4..4 + len)?;
        if tag == 1 {
            if sizes.is_some() {
                return None;
            }
            let large_unpacked = len >= 24 || unpacked == u32::MAX;
            let unpacked = if large_unpacked { qword(field, 0)? } else { u64::from(unpacked) };
            let packed = if len >= 24 || packed == u32::MAX { qword(field, if large_unpacked { 8 } else { 0 })? } else { u64::from(packed) };
            sizes = Some((packed, unpacked));
        }
        extra = extra.get(4 + len..)?;
    }
    sizes.or_else(|| (packed != u32::MAX && unpacked != u32::MAX).then_some((u64::from(packed), u64::from(unpacked))))
}

fn word(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn dword(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn qword(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}
