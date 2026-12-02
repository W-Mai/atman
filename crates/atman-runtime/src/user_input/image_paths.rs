use std::{borrow::Cow, ops::Range};

fn path_prefix(path: &str) -> bool {
    path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with('/')
        || (cfg!(windows)
            && (path.starts_with(".\\")
                || path.starts_with("..\\")
                || matches!(
                    path.as_bytes(),
                    [b'A'..=b'Z' | b'a'..=b'z', b':', b'/' | b'\\', ..]
                )))
}

/// Encode one file selection in the prompt's inline attachment syntax.
pub fn image_path_token(path: &str) -> String {
    let path = if path_prefix(path) {
        Cow::Borrowed(path)
    } else {
        Cow::Owned(format!("./{path}"))
    };
    if path.chars().any(char::is_whitespace) {
        format!(
            "@{}",
            serde_json::to_string(path.as_ref()).expect("strings serialize")
        )
    } else {
        format!("@{path}")
    }
}

pub(crate) fn inline_image_paths(line: &str) -> impl Iterator<Item = (Range<usize>, Cow<'_, str>)> {
    let mut consumed = 0;
    line.match_indices('@').filter_map(move |(start, _)| {
        if start < consumed
            || line[..start]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace())
        {
            return None;
        }
        let tail = &line[start + 1..];
        let (len, path) = if tail.strip_prefix('"').is_some_and(path_prefix) {
            let mut parser = serde_json::Deserializer::from_str(tail).into_iter::<String>();
            let path = parser.next()?.ok()?;
            let len = parser.byte_offset();
            if !path_prefix(&path)
                || tail[len..]
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_whitespace())
            {
                return None;
            }
            (len, Cow::Owned(path))
        } else if path_prefix(tail) {
            let len = tail.find(char::is_whitespace).unwrap_or(tail.len());
            (len, Cow::Borrowed(&tail[..len]))
        } else {
            return None;
        };
        consumed = start + 1 + len;
        Some((start..consumed, path))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_paths_round_trip_on_the_windows_host() {
        for path in [
            r"C:\Pictures\Two Words.png",
            "d:/Pictures/两 张.png",
            r"e:\Pictures\x.png",
        ] {
            let quoted = format!("@{}", serde_json::to_string(path).unwrap());
            let parsed = inline_image_paths(&quoted).next();
            if cfg!(windows) {
                let token = image_path_token(path);
                assert_eq!(
                    token,
                    if path.contains(' ') {
                        quoted.clone()
                    } else {
                        format!("@{path}")
                    }
                );
                assert_eq!(parsed, Some((0..quoted.len(), Cow::Owned(path.into()))));
                assert_eq!(
                    inline_image_paths(&token).next(),
                    Some((0..token.len(), Cow::Owned(path.into())))
                );
                assert!(std::path::Path::new(path).is_absolute());
            } else {
                assert!(parsed.is_none());
            }
        }
        for text in ["@C:relative.png", "@user@example.com"] {
            assert!(inline_image_paths(text).next().is_none());
        }
        let path = r".\sub\image.png";
        assert_eq!(
            inline_image_paths(&format!("@{path}")).next().is_some(),
            cfg!(windows)
        );
    }
}
