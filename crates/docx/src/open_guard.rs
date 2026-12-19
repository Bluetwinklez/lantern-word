//! Resource checks before the shared parser builds an XML tree.

pub(super) const MAX_XML_BYTES: usize = 64 << 20;
const MAX_DEPTH: usize = 256;

pub(super) fn check_part(name: &str, bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") || matches!(bytes.get(..2), Some(b"<\0" | b"\0<")) {
        return check_xml(bytes);
    }
    let head = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let first = head.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(head.len());
    let head = &head[first..];
    let xml_name = name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("xml") || ext.eq_ignore_ascii_case("rels"));
    if xml_name {
        return check_xml(bytes);
    }
    // HTML altChunks commonly start with this bare declaration. It has no entity
    // declarations or external subset, and the rest of the part is still checked.
    const HTML_DOCTYPE: &[u8] = b"<!DOCTYPE html>";
    if head.get(..HTML_DOCTYPE.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(HTML_DOCTYPE)) {
        return check_xml(&head[HTML_DOCTYPE.len()..]);
    }
    if head.starts_with(b"<") {
        return check_xml(bytes);
    }
    Ok(())
}

pub(super) fn check_xml(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() > MAX_XML_BYTES {
        return Err("XML part exceeds the 64 MiB document limit");
    }
    // Only ASCII syntax matters. Walk UTF-16 code units directly without transcoding the part.
    match bytes {
        [0xff, 0xfe, rest @ ..] => scan(rest.chunks_exact(2).map(|c| if c[1] == 0 { c[0] } else { 0 })),
        [0xfe, 0xff, rest @ ..] => scan(rest.chunks_exact(2).map(|c| if c[0] == 0 { c[1] } else { 0 })),
        [b'<', 0, ..] => scan(bytes.chunks_exact(2).map(|c| if c[1] == 0 { c[0] } else { 0 })),
        [0, b'<', ..] => scan(bytes.chunks_exact(2).map(|c| if c[0] == 0 { c[1] } else { 0 })),
        _ => scan(bytes.iter().copied()),
    }
}

fn scan(mut bytes: impl Iterator<Item = u8>) -> Result<(), &'static str> {
    let mut depth: usize = 0;
    while bytes.any(|b| b == b'<') {
        let Some(first) = bytes.next() else { break };
        match first {
            b'?' => skip_until(&mut bytes, b"?>"),
            b'!' => match bytes.next() {
                Some(b'-') if bytes.next() == Some(b'-') => skip_until(&mut bytes, b"-->"),
                Some(b'[') if b"CDATA[".iter().copied().all(|b| bytes.next() == Some(b)) => skip_until(&mut bytes, b"]]>"),
                _ => return Err("XML DTDs and entity declarations are not allowed"),
            },
            _ => {
                let mut quote = None;
                let mut last = first;
                for b in bytes.by_ref() {
                    match quote {
                        Some(q) if b == q => quote = None,
                        Some(_) => {}
                        None if matches!(b, b'\'' | b'"') => quote = Some(b),
                        None if b == b'>' => break,
                        None => {}
                    }
                    last = b;
                }
                if first == b'/' {
                    depth = depth.saturating_sub(1);
                } else {
                    if depth == MAX_DEPTH {
                        return Err("XML nesting exceeds the document depth limit");
                    }
                    if last != b'/' {
                        depth += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

fn skip_until(bytes: &mut impl Iterator<Item = u8>, end: &[u8]) {
    let mut matched = 0;
    for b in bytes {
        if b == end[matched] {
            matched += 1;
            if matched == end.len() {
                break;
            }
        } else {
            // The only overlapping prefixes of these delimiters repeat their first byte.
            matched = if b == end[0] { matched.min(end.len() - 1).max(1) } else { 0 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_only_reads_the_prefix_needed_for_rejection() {
        let reads = std::cell::Cell::new(0);
        let input = b"<x>".iter().copied().cycle().take(300_000).inspect(|_| reads.set(reads.get() + 1));
        assert!(scan(input).is_err());
        assert_eq!(reads.get(), 3 * (MAX_DEPTH + 1));
        let reads = std::cell::Cell::new(0);
        let input = b"<!DOCTYPE x ".iter().copied().chain(std::iter::repeat_n(b' ', 100_000)).inspect(|_| reads.set(reads.get() + 1));
        assert!(scan(input).is_err());
        assert_eq!(reads.get(), 3);
    }

    #[test]
    fn literal_markup_in_comments_cdata_and_processing_instructions_is_skipped() {
        assert!(check_xml(br#"<?pi <!DOCTYPE x?><x a=">"><!-- <!DOCTYPE x --><![CDATA[<!DOCTYPE x ]]]><y/></x>"#).is_ok());
    }
}
