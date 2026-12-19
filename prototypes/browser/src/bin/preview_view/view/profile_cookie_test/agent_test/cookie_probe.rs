use std::io::{self, BufRead as _, BufReader, Read};

/// A partial header block cannot establish whether the browser sent the marker.
pub(super) fn request(input: impl Read) -> io::Result<Option<(String, bool)>> {
    let mut lines = BufReader::new(input.take(8192)).lines();
    let Some(request) = lines.next().transpose()? else {
        return Ok(None);
    };
    let mut owner = false;
    for line in lines {
        let header = line?;
        if header.is_empty() {
            return Ok(Some((request, owner)));
        }
        if let Some((key, value)) = header.split_once(':')
            && key.eq_ignore_ascii_case("cookie")
        {
            owner |= value
                .split(';')
                .any(|field| field.trim() == "private_fixture=owner");
        }
    }
    Ok(None)
}

#[test]
fn only_complete_headers_can_confirm_presence_or_absence_of_the_owner_marker() -> io::Result<()> {
    let line = "GET /owner-check HTTP/1.1";
    let marked = format!("{line}\r\ncOoKiE: other=ok; private_fixture=owner\r\n");
    assert_eq!(request(marked.as_bytes())?, None);
    assert_eq!(
        request(format!("{marked}\r\n").as_bytes())?,
        Some((line.into(), true))
    );
    assert_eq!(
        request(format!("{line}\r\nCookie: xprivate_fixture=owner\r\n\r\n").as_bytes())?,
        Some((line.into(), false))
    );
    let oversized = format!("{line}\r\nX-Fill: {}\r\n\r\n", "x".repeat(8192));
    assert_eq!(request(oversized.as_bytes())?, None);
    Ok(())
}
