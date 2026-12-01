use std::{borrow::Cow, ops::Range};

fn path_prefix(path: &str) -> bool {
    path.starts_with("./") || path.starts_with("../") || path.starts_with('/')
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
