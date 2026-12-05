//! Text rules shared by every surface that shows tool output, tool input or timer text to a person:
//! the terminal UI and the daemon.
//!
//! Pure string code. Every value comes from a tool, a model or an MCP server, so text is stripped of
//! control characters, and a value that can hold a credential is hidden or reduced before it is shown.

/// What a hidden credential value is replaced with.
pub const HIDDEN: &str = "••••••••";

/// Keeps newlines and tabs and drops every other control character and terminal escape sequence:
/// `ESC [ ... final byte` and the one-character `U+009B` form, string sequences with their payload
/// (`ESC ]` title and link, `ESC P`, `ESC _`, `ESC ^`, `ESC X` and the `U+009D` form, up to BEL or
/// a string terminator), and `ESC` plus one other character. A bare carriage return starts the line
/// again, so a progress bar keeps its last state. Bidirectional overrides and isolates are dropped,
/// because they reorder what the reader sees.
pub fn clean_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut line_start = 0;
    let mut restart = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']' | 'P' | '_' | '^' | 'X') => skip_string(&mut chars),
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\u{9d}' | '\u{90}' | '\u{9f}' | '\u{9e}' | '\u{98}' => skip_string(&mut chars),
            '\r' => restart = chars.peek() != Some(&'\n'),
            '\n' => {
                restart = false;
                out.push(c);
                line_start = out.len();
            }
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() && c != '\t' => {}
            c => {
                if restart {
                    out.truncate(line_start);
                    restart = false;
                }
                out.push(c);
            }
        }
    }
    out
}

/// The rest of a `CSI` sequence: up to and including its final byte.
fn skip_csi(chars: &mut impl Iterator<Item = char>) {
    for next in chars {
        if ('\u{40}'..='\u{7e}').contains(&next) {
            break;
        }
    }
}

/// The rest of a string sequence: up to and including `BEL`, `U+009C` or `ESC \`.
fn skip_string(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) {
    while let Some(next) = chars.next() {
        match next {
            '\u{7}' | '\u{9c}' => break,
            '\u{1b}' if chars.peek() == Some(&'\\') => {
                chars.next();
                break;
            }
            _ => {}
        }
    }
}

/// `%5F` read as `_`, so `api%5Fkey` is matched as `api_key`. A `%` that is not followed by two hex
/// digits stays as it is.
fn percent_decoded(key: &str) -> std::borrow::Cow<'_, str> {
    if !key.contains('%') {
        return key.into();
    }
    let bytes = key.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = key
            .get(at + 1..at + 3)
            .filter(|hex| bytes[at] == b'%' && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned().into()
}

/// True for a field name that carries a credential: `spawn_token`, `api_key`, `private_key`,
/// `Authorization`, `password`. Separators and case are ignored. `max_tokens` is a count, not a
/// secret, so a name matches `token` only when it ends with it; `auth` and `pwd` match only as the
/// whole name. A plain `key` is a memory or map key, not a credential, so it stays visible. The
/// cards show such a value as hidden.
pub fn is_secret_key(key: &str) -> bool {
    let key: String = percent_decoded(key)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    key.ends_with("token")
        || matches!(key.as_str(), "auth" | "pwd" | "otp" | "pin")
        || [
            "secret",
            "password",
            "passwd",
            "passphrase",
            "authorization",
            "apikey",
            "privatekey",
            "sshkey",
            "accesskey",
            "credential",
            "cookie",
            "bearer",
            "sessionid",
            "jwt",
        ]
        .iter()
        .any(|word| key.contains(word))
}

/// A value that is one whole URL, without its login and without the value of a secret query
/// parameter. Any other text is returned as it is.
pub fn url_safe_text(text: &str) -> String {
    // A fetch tool trims the URL it is given, so a space or newline around it must not hide it.
    let url = text.trim();
    if url.contains("://") && !url.contains(char::is_whitespace) {
        safe_url(url)
    } else {
        text.to_owned()
    }
}

/// A key of a URL parameter whose value is a credential. Besides the usual credential names it
/// takes the ones that only mean something in a URL: signatures, `code`, `key` and `sas`.
fn url_secret_key(key: &str) -> bool {
    let plain: String = percent_decoded(key)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    is_secret_key(key)
        || matches!(
            plain.as_str(),
            "sig" | "signature" | "xamzsignature" | "code" | "key" | "sas"
        )
}

/// `a=b&c=d` with the value of every secret key hidden.
fn hide_pairs(pairs: &str) -> String {
    pairs
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((key, _)) if url_secret_key(key) => format!("{key}={HIDDEN}"),
            _ => pair.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// A URL without its login and without the value of any secret query or fragment parameter.
pub fn safe_url(url: &str) -> String {
    let url = clean_text(url).replace(['\n', '\t'], " ");
    let (url, fragment) = match url.split_once('#') {
        Some((url, fragment)) => (url, Some(hide_pairs(fragment))),
        None => (url.as_str(), None),
    };
    let (head, query) = match url.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (url, None),
    };
    let head = match head.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            format!("{scheme}://{host}{path}")
        }
        None => head.to_owned(),
    };
    let mut out = match query {
        Some(query) => format!("{head}?{}", hide_pairs(query)),
        None => head,
    };
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(&fragment);
    }
    out
}

fn is_auth_scheme(word: &str) -> bool {
    word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic")
}

/// Text with credentials hidden: the login of a URL, the value of a `key=value` or `key:value` word
/// whose key is a secret, the word after `Bearer` or `Basic`, the word after a `Secret-Name:`
/// header, `Secret-Name =` or a `--secret-flag` (whatever its length), and every `;` separated
/// part of a cookie. Whitespace is collapsed. Names are matched by key and shape only: a secret that
/// has neither (a bare token in prose) is left to the configured value redactor.
pub fn redact_line(text: &str) -> String {
    let cleaned = clean_text(text).replace(['\n', '\t'], " ");
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    let mut out = Vec::with_capacity(words.len());
    let mut hide_next = false;
    let mut scheme_next = false;
    for (index, &word) in words.iter().enumerate() {
        if hide_next {
            // The separator of `password = x` and the scheme of `Bearer x` are not the value.
            if matches!(word, "=" | ":") || is_auth_scheme(word) {
                out.push(word.to_owned());
            } else {
                hide_next = word.ends_with(';');
                out.push(HIDDEN.to_owned());
            }
            continue;
        }
        // A scheme word in prose ("Basic usage") hides only a long word: a short one is no token.
        if std::mem::take(&mut scheme_next) && word.chars().count() >= 8 {
            out.push(HIDDEN.to_owned());
            continue;
        }
        if is_auth_scheme(word) {
            scheme_next = true;
            out.push(word.to_owned());
            continue;
        }
        if let Some(at) = word.find(['=', ':']) {
            let (key, rest) = word.split_at(at);
            if is_secret_key(key) {
                let value = &rest[1..];
                if value.is_empty() || is_auth_scheme(value) {
                    hide_next = true;
                    out.push(word.to_owned());
                } else {
                    hide_next = value.ends_with(';');
                    out.push(format!("{key}{}{HIDDEN}", &rest[..1]));
                }
                continue;
            }
        } else if is_secret_key(word.trim_start_matches('-'))
            && (word.starts_with('-')
                || words
                    .get(index + 1)
                    .is_some_and(|next| next.starts_with(['=', ':'])))
        {
            // A flag (`--password x`) or a name followed by its separator (`password = x`).
            hide_next = true;
            out.push(word.to_owned());
            continue;
        }
        out.push(if word.contains("://") {
            safe_url(word)
        } else {
            word.to_owned()
        });
    }
    out.join(" ")
}

/// Whitespace runs folded to one space, no leading or trailing space, and a `…` after `limit`
/// characters.
pub fn one_line(text: &str, limit: usize) -> String {
    let mut line = String::new();
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            space = !line.is_empty();
            continue;
        }
        if std::mem::take(&mut space) {
            line.push(' ');
        }
        line.push(ch);
        if line.chars().count() >= limit {
            line.push('…');
            break;
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_cleaning_drops_string_sequences_with_payload_progress_bars_and_bidi_overrides() {
        for (raw, clean) in [
            ("a\u{1b}]0;window title\u{7}b", "ab"),
            (
                "a\u{1b}]8;;http://evil.test\u{1b}\\link\u{1b}]8;;\u{1b}\\b",
                "alinkb",
            ),
            ("a\u{9d}0;title\u{9c}b", "ab"),
            ("a\u{9b}31mb", "ab"),
            ("a\u{1b}[31mb\u{1b}[0m", "ab"),
            ("a\u{1b}Pdcs payload\u{1b}\\b", "ab"),
            ("50%\r100%", "100%"),
            ("a\r\nb\r\n", "a\nb\n"),
            ("done\r", "done"),
            ("x\n10%\r50%\r100%\ny", "x\n100%\ny"),
            ("gnp\u{202e}fdp.exe\u{2066}", "gnpfdp.exe"),
            ("tab\there", "tab\there"),
        ] {
            assert_eq!(clean_text(raw), clean, "{raw:?}");
        }
    }

    #[test]
    fn credential_names_are_hidden_and_counts_stay_visible() {
        for name in [
            "accessToken",
            "spawn_token",
            "private_key",
            "privateKey",
            "AWS_ACCESS_KEY_ID",
            "passphrase",
            "Bearer",
            "session_id",
            "jwt",
            "auth",
            "pwd",
            "ssh_key",
            "sshKey",
            "otp",
            "pin",
            "Authorization",
        ] {
            assert!(is_secret_key(name), "{name}");
        }
        for name in [
            "max_tokens",
            "key",
            "author",
            "authority",
            "pwd_len",
            "keys",
            "monkey",
            "pinned",
            "footprint",
            "spinner",
            "options",
        ] {
            assert!(!is_secret_key(name), "{name}");
        }
    }

    #[test]
    fn urls_lose_their_login_and_secret_parameters() {
        for (raw, safe) in [
            (
                "https://builder:ghp_SECRETvalue@github.com/org/repo.git",
                "https://github.com/org/repo.git",
            ),
            (
                "https://example.com/r.git?access_token=abc123&ref=main",
                "https://example.com/r.git?access_token=••••••••&ref=main",
            ),
            (
                "https://x.test/a?page=2&sig=zzz#access_token=t&section=3",
                "https://x.test/a?page=2&sig=••••••••#access_token=••••••••&section=3",
            ),
            (
                "https://x.test/a?page=2#section-3",
                "https://x.test/a?page=2#section-3",
            ),
        ] {
            assert_eq!(url_safe_text(raw), safe, "{raw}");
        }
        // Text that is not one whole URL is returned as it is.
        assert_eq!(
            url_safe_text("see https://u:p@h.test/x"),
            "see https://u:p@h.test/x"
        );
        assert_eq!(url_safe_text("plain"), "plain");
    }

    #[test]
    fn one_line_folds_whitespace_and_cuts_at_the_limit() {
        assert_eq!(one_line("  a \n\t b  c ", 40), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc…");
        assert_eq!(one_line("abc", 3), "abc…");
        assert_eq!(one_line("ab", 3), "ab");
        assert_eq!(one_line("   ", 3), "");
    }

    #[test]
    fn redact_line_hides_logins_secret_pairs_bearer_tokens_and_header_values() {
        let text = "spawn failed API_KEY=abc --token=xyz url https://u:p@h.example/x?password=1 \
                    Authorization: Bearer abcdefgh12345 max_tokens=5 Basic usage";
        let shown = redact_line(text);
        for secret in ["abc ", "xyz", "u:p", "password=1", "abcdefgh12345"] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        assert!(shown.contains("API_KEY=••••••••") && shown.contains("--token=••••••••"));
        assert!(
            shown.contains("max_tokens=5") && shown.contains("Basic usage"),
            "{shown}"
        );
        assert!(shown.contains("https://h.example/x?password=••••••••"));
        // A header name hides its value even without a scheme word; an ordinary word with a colon does not.
        let shown = redact_line("X-Api-Key: sk_live_0123456789 Note: connection refused");
        assert_eq!(shown, "X-Api-Key: •••••••• Note: connection refused");
    }

    #[test]
    fn redact_line_hides_flags_spaced_pairs_short_headers_cookies_and_encoded_names() {
        for (raw, shown) in [
            (
                "run --password hunter22 --verbose",
                "run --password •••••••• --verbose",
            ),
            ("--api-key sk-abc123 next", "--api-key •••••••• next"),
            ("--token abc", "--token ••••••••"),
            ("password = hunter2222 done", "password = •••••••• done"),
            ("password= hunter2 done", "password= •••••••• done"),
            ("password =hunter2 done", "password •••••••• done"),
            ("password: hunter2 done", "password: •••••••• done"),
            ("x-api-key:abcdefgh1234 done", "x-api-key:•••••••• done"),
            ("X-Api-Key: short", "X-Api-Key: ••••••••"),
            (
                "Authorization: Bearer abc",
                "Authorization: Bearer ••••••••",
            ),
            ("Authorization:Bearer abc", "Authorization:Bearer ••••••••"),
            (
                "Cookie: a=b; c=d; e=f next",
                "Cookie: •••••••• •••••••• •••••••• next",
            ),
            ("Set-Cookie: sid=1;Path=/ next", "Set-Cookie: •••••••• next"),
            ("api%5Fkey=abc123 next", "api%5Fkey=•••••••• next"),
            ("%70assword=abc123", "%70assword=••••••••"),
            (
                "https://h.test/x?api%5Fkey=abc&a=1",
                "https://h.test/x?api%5Fkey=••••••••&a=1",
            ),
            (
                r#"{"access_token":"abc123def"}"#,
                r#"{"access_token":••••••••"#,
            ),
            (r#""password": "hunter2""#, r#""password": ••••••••"#),
        ] {
            assert_eq!(redact_line(raw), shown, "{raw}");
        }
        // Counts, plain words and a name without a value stay as they are.
        for plain in [
            "max_tokens=5 limit:3 host:8080 pinned=1",
            "the token expired",
            "see --token-file x and --no-auth y",
            "100%zz=1 50%=2",
        ] {
            assert_eq!(redact_line(plain), plain, "{plain}");
        }
    }
}
