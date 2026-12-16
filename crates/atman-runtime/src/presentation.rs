//! Text rules shared by every surface that shows tool output, tool input or timer text to a person:
//! the terminal UI and the daemon.
//!
//! Pure string code. Every value comes from a tool, a model or an MCP server, so text is stripped of
//! control characters, and a value that can hold a credential is hidden or reduced before it is shown.

use crate::redact::Redactor;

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

/// A name without separators or case, percent-escapes read: `Api%5FKey` is `apikey`.
fn plain_name(key: &str) -> String {
    percent_decoded(key)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `pass` and `pw`: credential names in a flag, a form body or a URL (`--pass x`, `&pw=x`). They are
/// not in `is_secret_key`, because as a field name `pass` is as often a test result.
fn short_password_name(key: &str) -> bool {
    matches!(plain_name(key).as_str(), "pass" | "pw")
}

/// True for a field name that carries a credential: `spawn_token`, `api_key`, `private_key`,
/// `Authorization`, `password`. Separators and case are ignored. `max_tokens` is a count, not a
/// secret, so a name matches `token` only when it ends with it; `auth` and `pwd` match only as the
/// whole name. A plain `key` is a memory or map key, not a credential, so it stays visible. The
/// cards show such a value as hidden.
pub fn is_secret_key(key: &str) -> bool {
    let key = plain_name(key);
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
    is_secret_key(key)
        || short_password_name(key)
        || matches!(
            plain_name(key).as_str(),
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

/// An environment variable written in capitals, with a part that only means a credential:
/// `DB_PASS`, `MYSQL_PWD`, `WIFI_PSK`, `STRIPE_KEY`. Used only for `NAME=value` in a command line,
/// where a capitalised name is an assignment and hiding too much costs nothing.
fn env_secret_name(key: &str) -> bool {
    key.chars().any(|c| c.is_ascii_uppercase())
        && !key.chars().any(|c| c.is_ascii_lowercase())
        && key
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| matches!(part, "PASS" | "PWD" | "PASSWD" | "PSK" | "KEY"))
}

/// In a word without blanks that holds more than one pair (compact JSON, `a=b,c=d`): the end of the
/// first separator after `first` whose key is a credential. The value after it is the rest of the word.
fn later_secret_value(word: &str, first: usize) -> Option<usize> {
    let mut from = first + 1;
    for (at, separator) in word
        .char_indices()
        .filter(|(at, c)| *at > first && matches!(c, '=' | ':'))
    {
        let key = word[from..at]
            .rsplit([',', '{', '[', '(', ';', '&'])
            .next()
            .unwrap_or_default();
        if is_secret_key(key)
            || (separator == '=' && (env_secret_name(key) || short_password_name(key)))
        {
            return Some(at + 1);
        }
        from = at + 1;
    }
    None
}

/// Programs whose `-p` takes a password, and `login` for `docker login -p`.
///
/// shortcut: any earlier word of the line counts, not only the command that owns the flag; use a
/// real command split if `-p` after `mysql ... | other -p` ever matters.
const PASSWORD_PROGRAMS: [&str; 6] = [
    "sshpass",
    "mysql",
    "mysqldump",
    "mysqladmin",
    "mariadb",
    "login",
];

/// True when one of `earlier` is one of `programs`, by its last path part (`/usr/bin/mysql`).
fn runs_any(earlier: &[&str], programs: &[&str]) -> bool {
    earlier
        .iter()
        .any(|word| programs.contains(&word.rsplit('/').next().unwrap_or(word)))
}

/// The flag part of `--user=a:b`, `--proxy-user=a:b` or `-ua:b`, when a login is joined to it.
fn attached_login(word: &str) -> Option<&str> {
    let end = match word.split_once('=') {
        Some((flag @ ("--user" | "--proxy-user"), login)) if login.contains(':') => flag.len() + 1,
        _ if word.starts_with("-u") && !word.starts_with("--") && word[2..].contains(':') => 2,
        _ => return None,
    };
    (!word.contains("://")).then(|| &word[..end])
}

/// The quote that a value opens and does not close in the same word: `"a` of `"a b"`.
fn open_quote(value: &str) -> Option<char> {
    let mark = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    (!value[1..].contains(mark)).then_some(mark)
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
    // The hidden word follows a plain `word:` (not a header name or a JSON key).
    let mut prose_key = false;
    // The quote that closes a hidden value with blanks in it: the words up to it are dropped.
    let mut quote: Option<char> = None;
    for (index, &word) in words.iter().enumerate() {
        if let Some(mark) = quote {
            if word.contains(mark) {
                quote = None;
            }
            continue;
        }
        if hide_next {
            // The separator of `password = x` and the scheme of `Bearer x` are not the value.
            if matches!(word, "=" | ":") || is_auth_scheme(word) {
                out.push(word.to_owned());
                continue;
            }
            // `Fix auth: login redirect` is a sentence: a short lower-case word is no value.
            hide_next = false;
            let prose = std::mem::take(&mut prose_key)
                && word.len() < 8
                && word.bytes().all(|b| b.is_ascii_lowercase());
            if !prose {
                quote = open_quote(word);
                hide_next = word.ends_with(';') && quote.is_none();
                out.push(HIDDEN.to_owned());
                continue;
            }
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
        // `--user=name:secret`, `-uname:secret`: the login is joined to its flag.
        if let Some(flag) = attached_login(word) {
            out.push(format!("{flag}{HIDDEN}"));
            continue;
        }
        // `sshpass -p x`, `mysql -px`, `docker login -p x`: `-p` is a password only for these.
        if word.starts_with("-p")
            && !word.starts_with("--")
            && runs_any(&words[..index], &PASSWORD_PROGRAMS)
        {
            if word.len() > 2 {
                quote = open_quote(word[2..].trim_start_matches('='));
                out.push(format!("-p{HIDDEN}"));
                continue;
            }
            if index + 1 < words.len() {
                hide_next = true;
                out.push(word.to_owned());
                continue;
            }
        }
        // `curl -b 'sid=x'`: a cookie jar string.
        if word == "-b" && index + 1 < words.len() && runs_any(&words[..index], &["curl"]) {
            hide_next = true;
            out.push(word.to_owned());
            continue;
        }
        // `curl -u name:secret`: the login is the whole next word.
        if matches!(word, "-u" | "--user" | "--proxy-user")
            && words
                .get(index + 1)
                .is_some_and(|next| next.contains(':') && !next.contains("://"))
        {
            hide_next = true;
            out.push(word.to_owned());
            continue;
        }
        if let Some(at) = word.find(['=', ':']) {
            let (key, rest) = word.split_at(at);
            // A form body (`a=1&pass=x`) is one word: the last name before the separator counts.
            let name = key.rsplit('&').next().unwrap_or(key);
            if is_secret_key(name)
                || (rest.starts_with('=') && (env_secret_name(name) || short_password_name(name)))
            {
                let value = &rest[1..];
                if value.is_empty() || is_auth_scheme(value) {
                    hide_next = true;
                    prose_key = value.is_empty()
                        && rest == ":"
                        && key.bytes().all(|b| b.is_ascii_alphabetic())
                        && !["authorization", "cookie"]
                            .iter()
                            .any(|name| key.eq_ignore_ascii_case(name));
                    out.push(word.to_owned());
                } else {
                    quote = open_quote(value);
                    hide_next = value.ends_with(';') && quote.is_none();
                    out.push(format!("{key}{}{HIDDEN}", &rest[..1]));
                }
                continue;
            }
            // `{"env":"API_KEY=abc"}` has no blank before the pair: look at the later separators too.
            if !word.contains("://")
                && let Some(end) = later_secret_value(word, at)
            {
                quote = open_quote(&word[end..]);
                out.push(format!("{}{HIDDEN}", &word[..end]));
                continue;
            }
        } else if (is_secret_key(word.trim_start_matches('-'))
            || (word.starts_with("--") && short_password_name(word)))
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

/// Bytes dropped at the end of a window that has no blank to cut at.
const WINDOW_EDGE: usize = 24;

fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// One line of text for a person: cleaned, masked by shape with `redact_line`, masked by the Flow's
/// value patterns, and only then cut to `limit` bytes. The work is bounded by a window of four times
/// `limit` taken from the raw text first, so the size of the input does not decide the cost. The
/// last word of a window that cuts the text (or its last `WINDOW_EDGE` bytes when it has no blank)
/// is dropped before masking: a token cut in half is too short for any pattern, so it would show
/// as a prefix. The flag says that text was left out, by the window or by the cut.
///
/// shortcut: control sequences and blanks beyond the window are not counted, so a text that is
/// mostly escape codes shows less; raise the factor if that matters.
pub fn masked_line(text: &str, limit: usize, redactor: &Redactor) -> (String, bool) {
    let text = text.trim_start();
    let window = floor_boundary(text, limit.saturating_mul(4));
    let mut kept = &text[..window];
    if window < text.len() && !text[window..].starts_with(char::is_whitespace) {
        kept = match kept.rsplit_once(char::is_whitespace) {
            Some((head, _)) => head,
            None => &kept[..floor_boundary(kept, kept.len().saturating_sub(WINDOW_EDGE))],
        };
    }
    let masked = redact_line(kept);
    let masked = redactor.redact(&masked).0;
    let end = floor_boundary(&masked, limit);
    (
        masked[..end].to_owned(),
        end < masked.len() || window < text.len(),
    )
}

/// The call a tool use is about: a `capability.call` is shown as its target and that target's
/// arguments, every other call as it is.
pub fn presented_tool_use<'a>(
    name: &'a str,
    input: &'a serde_json::Value,
) -> (&'a str, &'a serde_json::Value) {
    if name == "capability.call"
        && let Some(target) = input
            .pointer("/ref/name")
            .and_then(serde_json::Value::as_str)
        && let Some(arguments) = input.get("input").filter(|value| value.is_object())
    {
        (target, arguments)
    } else {
        (name, input)
    }
}

/// The only fields of a tool input that leave the process, by name. What a call is about: a file, a
/// command, an address, a search. A field that carries a body (`content`, `new_str`, `text`), a
/// secret (`token`, `env`) or anything else is not listed, so it never leaves, whatever its tool.
const INPUT_FIELDS: &[&str] = &[
    "path", "paths", "file", "target", "cmd", "command", "cwd", "url", "query", "pattern", "name",
    "server", "tool", "handle", "topic", "title", "kind",
];
/// A `paths` list shows at most this many entries.
const INPUT_LIST_ENTRIES: usize = 8;
/// Bytes of one field of the input view, after masking.
pub const INPUT_FIELD_BYTES: usize = 512;
/// Bytes of the whole input view once serialized. Over this the view is left out entirely, so a
/// reader never gets half of a call.
pub const INPUT_VIEW_BYTES: usize = 2048;

/// The audited fields of a tool input, each one masked and bounded with `masked_line`, or `None`
/// when the input has none or the result is over `INPUT_VIEW_BYTES`. An allow-list, not a filter:
/// a name that is not in `INPUT_FIELDS` is dropped, a value that is not a string (or, for `paths`,
/// a list of strings) is dropped, and a cut value ends in `…`.
pub fn tool_input_view(
    input: &serde_json::Value,
    redactor: &Redactor,
) -> Option<serde_json::Value> {
    let object = input.as_object()?;
    let show = |text: &str| {
        let (mut shown, cut) = masked_line(text, INPUT_FIELD_BYTES, redactor);
        if cut {
            shown.push('…');
        }
        (!shown.is_empty() && shown != "…").then_some(shown)
    };
    let mut view = serde_json::Map::new();
    for field in INPUT_FIELDS {
        let value = match object.get(*field) {
            Some(serde_json::Value::String(text)) => show(text).map(serde_json::Value::String),
            Some(serde_json::Value::Array(items)) => {
                let items: Vec<_> = items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(show)
                    .take(INPUT_LIST_ENTRIES)
                    .map(serde_json::Value::String)
                    .collect();
                (!items.is_empty()).then_some(serde_json::Value::Array(items))
            }
            _ => None,
        };
        if let Some(value) = value {
            view.insert((*field).to_owned(), value);
        }
    }
    let view = serde_json::Value::Object(view);
    (view.as_object().is_some_and(|view| !view.is_empty())
        && serde_json::to_vec(&view).is_ok_and(|bytes| bytes.len() <= INPUT_VIEW_BYTES))
    .then_some(view)
}

/// Nodes of a tool schema that are read before the rest is left out.
const SCHEMA_NODES: usize = 256;
/// How deep a tool schema is followed.
const SCHEMA_DEPTH: usize = 6;
/// Bytes of a tool schema once serialized, after masking. Over this it is left out entirely.
pub const SCHEMA_VIEW_BYTES: usize = 4096;

/// A tool's input schema as a server published it, reduced to what a parameter table needs and
/// masked. The server decides every word of it, so this is an allow-list too: the type, a
/// description, the allowed values, the bounds, `required`, and the structure that holds them
/// (`properties`, `items`, `anyOf`, `oneOf`, `allOf`, `additionalProperties`). A `default`, an
/// `example`, a `const`, a `$ref` and every keyword that is not listed are dropped, because a
/// default or an example is where a pasted credential would sit. Every string is cleaned and
/// masked with `masked_line`. At most `SCHEMA_NODES` nodes are read, so a huge schema costs a
/// bounded amount of work; a schema that is cut short, over `SCHEMA_VIEW_BYTES`, or not an object
/// is left out (`None`) rather than shown half.
pub fn tool_schema_view(
    schema: &serde_json::Value,
    redactor: &Redactor,
) -> Option<serde_json::Value> {
    let mut budget = SCHEMA_NODES;
    let view = schema_node(schema, 0, &mut budget, redactor)?;
    (serde_json::to_vec(&view).ok()?.len() <= SCHEMA_VIEW_BYTES).then_some(view)
}

fn schema_text(text: &str, limit: usize, redactor: &Redactor) -> serde_json::Value {
    let (mut shown, cut) = masked_line(text, limit, redactor);
    if cut {
        shown.push('…');
    }
    serde_json::Value::String(shown)
}

fn schema_node(
    schema: &serde_json::Value,
    depth: usize,
    budget: &mut usize,
    redactor: &Redactor,
) -> Option<serde_json::Value> {
    use serde_json::Value;
    let object = schema.as_object()?;
    *budget = budget.checked_sub(1)?;
    if depth > SCHEMA_DEPTH {
        return None;
    }
    let mut view = serde_json::Map::new();
    for (key, value) in object {
        let shown = match (key.as_str(), value) {
            ("type", Value::String(_)) => Some(schema_text(value.as_str()?, 32, redactor)),
            ("type", Value::Array(types)) => Some(Value::Array(
                types
                    .iter()
                    .filter_map(Value::as_str)
                    .take(8)
                    .map(|text| schema_text(text, 32, redactor))
                    .collect(),
            )),
            ("description" | "title" | "format", Value::String(text)) => {
                Some(schema_text(text, 512, redactor))
            }
            ("required", Value::Array(names)) => Some(Value::Array(
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .take(64)
                    .map(|name| schema_text(name, 128, redactor))
                    .collect(),
            )),
            ("enum", Value::Array(values)) => Some(Value::Array(
                values
                    .iter()
                    .take(24)
                    .filter_map(|value| match value {
                        Value::String(text) => Some(schema_text(text, 128, redactor)),
                        Value::Number(_) | Value::Bool(_) => Some(value.clone()),
                        _ => None,
                    })
                    .collect(),
            )),
            (
                "minimum" | "maximum" | "minLength" | "maxLength" | "minItems" | "maxItems",
                Value::Number(_),
            ) => Some(value.clone()),
            ("properties", Value::Object(properties)) => {
                let mut shown = serde_json::Map::new();
                for (name, property) in properties.iter().take(48) {
                    let (name, _) = masked_line(name, 128, redactor);
                    // A property that is not an object (`true`) says nothing a table can show.
                    let node = match property {
                        Value::Object(_) => schema_node(property, depth + 1, budget, redactor)?,
                        _ => Value::Object(serde_json::Map::new()),
                    };
                    shown.insert(name, node);
                }
                Some(Value::Object(shown))
            }
            ("items" | "additionalProperties", Value::Object(_)) => {
                Some(schema_node(value, depth + 1, budget, redactor)?)
            }
            ("additionalProperties", Value::Bool(_)) => Some(value.clone()),
            ("anyOf" | "oneOf" | "allOf", Value::Array(variants)) => Some(Value::Array(
                variants
                    .iter()
                    .take(8)
                    .map(|variant| schema_node(variant, depth + 1, budget, redactor))
                    .collect::<Option<_>>()?,
            )),
            _ => None,
        };
        if let Some(shown) = shown {
            view.insert(key.clone(), shown);
        }
    }
    Some(Value::Object(view))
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

    #[test]
    fn redact_line_hides_a_quoted_value_up_to_its_closing_quote() {
        for (raw, shown) in [
            (r#"PASSWORD="a b v" next"#, "PASSWORD=•••••••• next"),
            ("--password 'a b v' next", "--password •••••••• next"),
            ("TOKEN='abc def v' next", "TOKEN=•••••••• next"),
            (r#"password = "a b v" next"#, "password = •••••••• next"),
            (
                r#"{"password": "a b v", "n": 1}"#,
                r#"{"password": •••••••• "n": 1}"#,
            ),
            (r#"x=1,password="a b v" next"#, "x=1,password=•••••••• next"),
            (r#"--password "v" next"#, "--password •••••••• next"),
            // A quoted cookie value that ends a word with `;` does not hide what follows the quote.
            (
                "COOKIE='a=b; c=d' https://h.test/x",
                "COOKIE=•••••••• https://h.test/x",
            ),
            // Never closed: the rest is gone, not shown.
            ("--password 'a b v", "--password ••••••••"),
        ] {
            assert_eq!(redact_line(raw), shown, "{raw}");
        }
    }

    #[test]
    fn redact_line_keeps_a_short_plain_word_after_a_colon_name_in_a_sentence() {
        for plain in [
            "Fix auth: login redirect",
            "Reset the password: click the link",
            "token: expired now",
            "Password: please wait",
        ] {
            assert_eq!(redact_line(plain), plain, "{plain}");
        }
        // A value shape, a header name, a JSON key and `key=value` are still hidden.
        for (raw, shown) in [
            ("set password: hunter2 now", "set password: •••••••• now"),
            ("Password: abcdefgh now", "Password: •••••••• now"),
            ("auth: \"a b c\" now", "auth: •••••••• now"),
            ("Cookie: abc now", "Cookie: •••••••• now"),
            ("Authorization: abc now", "Authorization: •••••••• now"),
            ("X-Api-Key: abc now", "X-Api-Key: •••••••• now"),
            ("{\"token\": abc}", "{\"token\": ••••••••"),
            ("auth=login redirect", "auth=•••••••• redirect"),
            ("password= abc now", "password= •••••••• now"),
            ("auth: ABCDEF now", "auth: •••••••• now"),
            ("token:abc now", "token:•••••••• now"),
            ("password = abc now", "password = •••••••• now"),
            (
                "auth: login --password 'a b'",
                "auth: login --password ••••••••",
            ),
        ] {
            assert_eq!(redact_line(raw), shown, "{raw}");
        }
    }

    #[test]
    fn redact_line_hides_short_password_flags_pass_names_and_joined_logins() {
        for (raw, shown) in [
            ("sshpass -p v ssh host", "sshpass -p •••••••• ssh host"),
            (
                "/usr/bin/sshpass -p v ssh",
                "/usr/bin/sshpass -p •••••••• ssh",
            ),
            (
                "docker login -u me -p v reg.test",
                "docker login -u me -p •••••••• reg.test",
            ),
            ("mysql -pv -h db", "mysql -p•••••••• -h db"),
            ("mysql -p=v -h db", "mysql -p•••••••• -h db"),
            ("mysql -p'a b' -h db", "mysql -p•••••••• -h db"),
            ("run --pass v next", "run --pass •••••••• next"),
            ("run --pw v next", "run --pw •••••••• next"),
            ("run --pass=v --pw=w", "run --pass=•••••••• --pw=••••••••"),
            (
                "https://h.test/x?pass=v&a=1",
                "https://h.test/x?pass=••••••••&a=1",
            ),
            (
                "https://h.test/x?a=1&pw=v",
                "https://h.test/x?a=1&pw=••••••••",
            ),
            (
                "curl -d 'user=a&pass=v' x",
                "curl -d 'user=a&pass=•••••••• x",
            ),
            ("-d a=1&pwd=v next", "-d a=1&pwd=•••••••• next"),
            ("a&pass=v", "a&pass=••••••••"),
            // shortcut: a plain `pass=1` is hidden too, as a test count is rarely written so.
            ("pass=1 next", "pass=•••••••• next"),
            (
                "curl -b 'sid=v; x=y' https://h.test",
                "curl -b •••••••• https://h.test",
            ),
            (
                "curl -b sid=v https://h.test",
                "curl -b •••••••• https://h.test",
            ),
            (
                "curl -uadmin:v https://h.test",
                "curl -u•••••••• https://h.test",
            ),
            (
                "curl --user=admin:v https://h.test",
                "curl --user=•••••••• https://h.test",
            ),
            (
                "curl --proxy-user admin:v https://h.test",
                "curl --proxy-user •••••••• https://h.test",
            ),
            (
                "curl --proxy-user=admin:v https://h.test",
                "curl --proxy-user=•••••••• https://h.test",
            ),
        ] {
            assert_eq!(redact_line(raw), shown, "{raw}");
        }
        // `-p` is a port or a mode outside the password programs; `pass` stays a plain name.
        for plain in [
            "ssh -p 22 host",
            "mkdir -p a/b",
            "docker run -p 80:80 img",
            "mysql -p",
            "git branch -b x",
            "passed=3 --pass-file x --passthrough y",
            "curl --user-agent x -ufoo https://h.test",
        ] {
            assert_eq!(redact_line(plain), plain, "{plain}");
        }
    }

    #[test]
    fn redact_line_hides_a_pair_that_follows_another_in_the_same_word() {
        for (raw, shown) in [
            (
                r#"{"note":"x","env":"API_KEY=abc123 next"#,
                r#"{"note":"x","env":"API_KEY=•••••••• next"#,
            ),
            (
                r#"{"a":1,"password":"hunter2222","b":2}"#,
                r#"{"a":1,"password":••••••••"#,
            ),
            ("a=1,token=abc,b=2", "a=1,token=••••••••"),
            ("x:1;DB_PASS=hunter2222", "x:1;DB_PASS=••••••••"),
        ] {
            assert_eq!(redact_line(raw), shown, "{raw}");
        }
        // Counts, plain pairs and a URL keep their shape.
        for plain in ["a=1,b=2,c:3", r#"{"a":1,"b":"x"}"#] {
            assert_eq!(redact_line(plain), plain, "{plain}");
        }
        assert_eq!(
            redact_line("https://h.test/x?token=abc&a=2"),
            "https://h.test/x?token=••••••••&a=2"
        );
    }

    #[test]
    fn redact_line_hides_capitalised_credential_assignments_and_a_curl_login() {
        for (raw, shown) in [
            (
                "DB_PASS=hunter2 MYSQL_PWD=x cargo run",
                "DB_PASS=•••••••• MYSQL_PWD=•••••••• cargo run",
            ),
            (
                "WIFI_PSK=abc STRIPE_KEY=sk_x go",
                "WIFI_PSK=•••••••• STRIPE_KEY=•••••••• go",
            ),
            (
                "curl -u admin:s3cret https://h.test/x",
                "curl -u •••••••• https://h.test/x",
            ),
            (
                "curl --user admin:s3cret https://h.test/x",
                "curl --user •••••••• https://h.test/x",
            ),
        ] {
            assert_eq!(redact_line(raw), shown, "{raw}");
        }
        // A lower-case name, a name without a credential part and a flag without a login stay.
        for plain in ["mypass=1 PATH=/bin KEYS=1 SPINNER=x", "ls -u", "id -u root"] {
            assert_eq!(redact_line(plain), plain, "{plain}");
        }
        // shortcut: `-u` followed by `a:b` is taken for a login whatever the program is.
        assert_eq!(redact_line("ssh -u host:22"), "ssh -u ••••••••");
    }

    fn hostile_redactor() -> Redactor {
        Redactor::builtin()
    }

    #[test]
    fn masked_line_hides_every_known_shape_then_cuts() {
        let secret_shapes = [
            ("API_KEY=sk_live_abcdef0123 make", "abcdef0123"),
            ("DB_PASS=hunter2222 psql", "hunter2222"),
            ("run --password hunter2222 next", "hunter2222"),
            ("run --token=tok_0123456789 next", "tok_0123456789"),
            ("run --api-key tok_0123456789 next", "tok_0123456789"),
            (
                "curl -H 'Authorization: Bearer abcdefgh01234567' x",
                "abcdefgh01234567",
            ),
            ("curl -H 'X-Api-Key: shortval' x", "shortval"),
            (
                "git clone https://bob:ghp_Secret0123@git.test/r.git",
                "ghp_Secret0123",
            ),
            (
                "curl 'https://h.test/x?access_token=tok_0123456789&a=1'",
                "tok_0123456789",
            ),
            ("curl -u admin:s3cretpass https://h.test", "s3cretpass"),
            ("echo sk-abcdefghijklmnop1234567890", "abcdefghijklmnop"),
        ];
        for (raw, secret) in secret_shapes {
            let (shown, _) = masked_line(raw, 512, &hostile_redactor());
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        let (shown, cut) = masked_line("  ls -la src", 512, &hostile_redactor());
        assert_eq!((shown.as_str(), cut), ("ls -la src", false));
        // The cut comes last: a value that sits across the cut is gone, not half shown.
        let (shown, cut) = masked_line("PASS=abcdefghij tail", 8, &hostile_redactor());
        assert!(cut && !shown.contains("abc"), "{shown}");
    }

    #[test]
    fn masked_line_reads_only_a_window_of_a_huge_text() {
        let huge = format!("{} DB_PASS=hunter2222", "a ".repeat(5_000_000));
        let started = std::time::Instant::now();
        let (shown, cut) = masked_line(&huge, 64, &hostile_redactor());
        assert!(cut && shown.len() <= 64);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        // Text beyond the window counts as left out even when what is left fits the limit.
        let gap = format!("a{}b", " ".repeat(1000));
        assert_eq!(
            masked_line(&gap, 64, &hostile_redactor()),
            ("a".to_owned(), true)
        );
        // A window and a cut never split a character.
        let (shown, _) = masked_line(&"é".repeat(1000), 64, &hostile_redactor());
        assert_eq!(shown, "é".repeat(32));
    }

    #[test]
    fn masked_line_never_shows_a_token_that_the_window_cut_in_half() {
        let redactor = hostile_redactor();
        // 2048 bytes is the window of a 512 byte limit. Blanks bring a half token inside the limit.
        for (token, fragment) in [
            ("sk-abcdefghijklmnopqrstuvwx1234", "sk-"),
            ("Bearer abcdefghijklmnop", "abc"),
            ("ghp_abcdefghijklmnopqrstuvwx0123", "ghp"),
        ] {
            // `kept` bytes of the token fall inside the window; the rest is beyond it.
            for kept in 1..token.len() {
                let raw = format!("ls{}{token}", " ".repeat(2048 - 2 - kept));
                let (shown, cut) = masked_line(&raw, 512, &redactor);
                assert!(cut && !shown.contains(fragment), "{kept} {token}: {shown}");
            }
        }
        // A window that ends exactly before a blank cut no word: the last one stays.
        let raw = format!("{}{}a tail", "a       ".repeat(31), " ".repeat(7));
        assert_eq!(raw.as_bytes()[256], b' ');
        let (shown, cut) = masked_line(&raw, 64, &redactor);
        assert!(cut && shown == vec!["a"; 32].join(" "), "{shown}");
        // No blank at all: the last 24 bytes of the window go, and the limit still applies. With a
        // limit under 8 they take the whole window.
        assert_eq!(masked_line(&"a".repeat(100), 4, &redactor).0, "");
        let (shown, cut) = masked_line(&"a".repeat(3000), 512, &redactor);
        assert!(cut && shown.len() == 512);
        assert_eq!(masked_line(&"a".repeat(100), 8, &redactor).0, "a".repeat(8));
    }

    #[test]
    fn tool_input_view_keeps_only_the_listed_fields_masked_and_bounded() {
        let redactor = hostile_redactor();
        let input = serde_json::json!({
            "path": "src/main.rs",
            "content": "fn main() { let key = \"sk-abcdefghijklmnop1234567890\"; }",
            "new_str": "body text",
            "old_str": "old body",
            "token": "tok_0123456789",
            "password": "hunter2222",
            "env": {"API_KEY": "abc"},
            "command": "DB_PASS=hunter2222 psql --password hunter2222 -h db",
            "url": "https://bob:pw@h.test/x?access_token=tok_0123456789&a=1",
            "query": "how to read",
            "paths": ["a.rs", 7, "b.rs"],
            "cwd": 5,
            "name": "",
        });
        let view = tool_input_view(&input, &redactor).unwrap();
        assert_eq!(
            view,
            serde_json::json!({
                "path": "src/main.rs",
                "paths": ["a.rs", "b.rs"],
                "command": "DB_PASS=•••••••• psql --password •••••••• -h db",
                "url": "https://h.test/x?access_token=••••••••&a=1",
                "query": "how to read",
            })
        );
        // Nothing that is not listed, however harmless it looks.
        for dropped in [
            "content", "new_str", "old_str", "token", "password", "env", "cwd", "name",
        ] {
            assert!(view.get(dropped).is_none(), "{dropped}");
        }
        // Only unlisted fields: nothing to show.
        assert!(tool_input_view(&serde_json::json!({"content": "x"}), &redactor).is_none());
        assert!(tool_input_view(&serde_json::json!("path"), &redactor).is_none());
    }

    #[test]
    fn tool_input_view_cuts_a_long_value_and_drops_an_oversized_view() {
        let redactor = hostile_redactor();
        let long = "x".repeat(2000);
        let view = tool_input_view(&serde_json::json!({"command": long}), &redactor).unwrap();
        let shown = view["command"].as_str().unwrap();
        assert!(shown.ends_with('…') && shown.len() <= INPUT_FIELD_BYTES + '…'.len_utf8());
        // Eight entries of the longest field are over the whole-view limit: no half view.
        let paths: Vec<_> = (0..12)
            .map(|index| format!("{index}{}", "p".repeat(600)))
            .collect();
        let input = serde_json::json!({"paths": paths, "command": "c".repeat(600)});
        assert!(tool_input_view(&input, &redactor).is_none());
        // The list shows at most eight entries.
        let paths: Vec<_> = (0..12).map(|index| format!("p{index}")).collect();
        let view = tool_input_view(&serde_json::json!({"paths": paths}), &redactor).unwrap();
        assert_eq!(view["paths"].as_array().unwrap().len(), 8);
    }

    #[test]
    fn a_tool_schema_keeps_the_table_and_drops_defaults_examples_and_unknown_keywords() {
        let redactor = hostile_redactor();
        let schema = serde_json::json!({
            "type": "object",
            "description": "Run a query. Use API_KEY=abc123 to sign in.",
            "required": ["sql"],
            "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {
                "sql": {"type": "string", "description": "The text", "default": "select sk-abcdefghijklmnop1234567890", "examples": ["x"]},
                "mode": {"type": ["string", "null"], "enum": ["fast", "slow", 3, true, {"a": 1}], "const": "fast"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10, "x-internal": "yes"},
                "tags": {"type": "array", "items": {"type": "string"}},
                "any": true,
                "pick": {"anyOf": [{"type": "string"}, {"type": "number"}], "$ref": "#/$defs/x"},
                "API_KEY=abc123": {"type": "string"}
            },
            "additionalProperties": false,
            "$defs": {"x": {"type": "string"}}
        });
        let view = tool_schema_view(&schema, &redactor).unwrap();
        assert_eq!(
            view,
            serde_json::json!({
                "type": "object",
                "description": "Run a query. Use API_KEY=•••••••• to sign in.",
                "required": ["sql"],
                "properties": {
                    "sql": {"type": "string", "description": "The text"},
                    "mode": {"type": ["string", "null"], "enum": ["fast", "slow", 3, true]},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "any": {},
                    "pick": {"anyOf": [{"type": "string"}, {"type": "number"}]},
                    "API_KEY=••••••••": {"type": "string"}
                },
                "additionalProperties": false
            })
        );
        // Not an object schema: nothing to show.
        assert!(tool_schema_view(&serde_json::json!(true), &redactor).is_none());
    }

    #[test]
    fn a_tool_schema_that_is_too_big_or_too_deep_is_left_out_not_cut() {
        let redactor = hostile_redactor();
        // More nodes than the budget reads.
        let many: serde_json::Map<_, _> = (0..40)
            .map(|index| {
                let inner: serde_json::Map<_, _> = (0..10)
                    .map(|inner| (format!("p{inner}"), serde_json::json!({"type": "string"})))
                    .collect();
                (
                    format!("g{index}"),
                    serde_json::json!({"type": "object", "properties": inner}),
                )
            })
            .collect();
        let wide = serde_json::json!({"type": "object", "properties": many});
        assert!(tool_schema_view(&wide, &redactor).is_none());
        // Many nodes that are small: the node budget, not the size limit, leaves it out.
        let empty: serde_json::Map<_, _> = (0..48)
            .map(|inner| (format!("p{inner}"), serde_json::json!({})))
            .collect();
        let groups: serde_json::Map<_, _> = (0..6)
            .map(|index| {
                (
                    format!("g{index}"),
                    serde_json::json!({"properties": empty}),
                )
            })
            .collect();
        let nodes = serde_json::json!({"properties": groups});
        assert!(serde_json::to_vec(&nodes).unwrap().len() < SCHEMA_VIEW_BYTES);
        assert!(tool_schema_view(&nodes, &redactor).is_none());
        // A long property name is cut where a masked string is.
        let named = serde_json::json!({"properties": {"n".repeat(300): {}}});
        let view = tool_schema_view(&named, &redactor).unwrap();
        assert_eq!(
            view["properties"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap()
                .len(),
            128
        );
        // Deeper than the depth limit.
        let mut deep = serde_json::json!({"type": "string"});
        for _ in 0..10 {
            deep = serde_json::json!({"type": "array", "items": deep});
        }
        assert!(tool_schema_view(&deep, &redactor).is_none());
        // Over the size limit once serialized: long descriptions on a few properties.
        let long = "w ".repeat(400);
        let heavy: serde_json::Map<_, _> = (0..12)
            .map(|index| {
                (
                    format!("p{index}"),
                    serde_json::json!({"description": long}),
                )
            })
            .collect();
        let heavy = serde_json::json!({"properties": heavy});
        assert!(tool_schema_view(&heavy, &redactor).is_none());
        // Just under every limit is shown.
        let small = serde_json::json!({"properties": {"a": {"description": "d"}}});
        assert!(tool_schema_view(&small, &redactor).is_some());
    }

    #[test]
    fn the_input_view_limit_and_the_schema_depth_and_property_limits_hold_at_the_edge() {
        let redactor = hostile_redactor();
        // Whole view: exactly INPUT_VIEW_BYTES is shown, one byte more is left out.
        let view_of = |last: usize| {
            serde_json::json!({
                "path": "x".repeat(512),
                "cmd": "x".repeat(512),
                "command": "x".repeat(512),
                "query": "x".repeat(last),
            })
        };
        let at_limit = tool_input_view(&view_of(468), &redactor).unwrap();
        assert_eq!(
            serde_json::to_vec(&at_limit).unwrap().len(),
            INPUT_VIEW_BYTES
        );
        assert!(tool_input_view(&view_of(469), &redactor).is_none());
        // Depth: the root is 0 and a node deeper than SCHEMA_DEPTH is left out.
        let nested = |levels: usize| {
            let mut schema = serde_json::json!({"type": "string"});
            for _ in 0..levels {
                schema = serde_json::json!({"type": "array", "items": schema});
            }
            schema
        };
        assert!(tool_schema_view(&nested(SCHEMA_DEPTH), &redactor).is_some());
        assert!(tool_schema_view(&nested(SCHEMA_DEPTH + 1), &redactor).is_none());
        // Properties: 48 are read and a 49th is not shown.
        let properties = |count: usize| {
            let map: serde_json::Map<_, _> = (0..count)
                .map(|index| (format!("p{index:02}"), serde_json::json!({})))
                .collect();
            serde_json::json!({"properties": map})
        };
        let shown = |count| {
            tool_schema_view(&properties(count), &redactor).unwrap()["properties"]
                .as_object()
                .unwrap()
                .len()
        };
        assert_eq!((shown(48), shown(49)), (48, 48));
    }

    #[test]
    fn a_capability_call_without_an_object_input_is_shown_as_it_is() {
        for input in [
            serde_json::json!({"ref": {"name": "fs.read"}, "input": "path"}),
            serde_json::json!({"ref": {"name": "fs.read"}}),
            serde_json::json!({"ref": {"name": 7}, "input": {"path": "a"}}),
        ] {
            let (tool, arguments) = presented_tool_use("capability.call", &input);
            assert_eq!((tool, arguments), ("capability.call", &input));
        }
    }

    #[test]
    fn a_capability_call_is_shown_as_its_target() {
        let input = serde_json::json!({"ref": {"name": "fs.read"}, "input": {"path": "a"}});
        let (tool, arguments) = presented_tool_use("capability.call", &input);
        assert_eq!(
            (tool, arguments),
            ("fs.read", &serde_json::json!({"path": "a"}))
        );
        let (tool, arguments) = presented_tool_use("fs.read", &input);
        assert_eq!((tool, arguments), ("fs.read", &input));
    }
}
