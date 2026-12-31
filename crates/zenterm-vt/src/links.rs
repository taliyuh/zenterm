//! Web addresses in the text on the screen.

use regex::Regex;
use std::ops::Range;
use std::sync::LazyLock;

/// An address and everything up to the next character no address has;
/// `address_len` then finds where it really ends. Servers on this computer
/// count without `http://` too, as many print only `localhost:8080`.
static URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    let rest = r#"[^\s<>\[\]'"`\x{2500}-\x{257F}]*"#;
    Regex::new(&format!(
        r"https?://(?:\[[0-9A-Fa-f:.]+\])?{rest}|(?:localhost|127\.0\.0\.1|0\.0\.0\.0):\d{{1,5}}\b(?:/{rest})?"
    ))
    .expect("url regex")
});

/// Whether `c` can be part of what `find_urls` finds. Square brackets are, for
/// `http://[::1]:8000/`.
#[inline]
pub(crate) fn is_url_char(c: char) -> bool {
    !c.is_whitespace()
        && !matches!(c, '\0' | '<' | '>' | '\'' | '"' | '`' | '\u{2500}'..='\u{257F}')
}

pub(crate) fn has_scheme(text: &str) -> bool {
    text.starts_with("https://") || text.starts_with("http://")
}

/// Where the web addresses in `text` are.
pub(crate) fn find_urls(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(m) = URL_RE.find_at(text, from) {
        let scheme = if has_scheme(m.as_str()) { m.as_str().find("://").map_or(0, |i| i + 3) } else { 0 };
        let len = scheme + address_len(&m.as_str()[scheme..]);
        let before = text[..m.start()].chars().next_back();
        // `redis://localhost:6379` or `me@localhost:22` is not a web server.
        let part_of_other = scheme == 0
            && before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '/' | '@' | '.' | '-' | '_' | ':'));
        if len == scheme || part_of_other {
            from = m.end();
        } else {
            from = m.start() + len;
            found.push(m.start()..from);
        }
    }
    found
}

/// How much of `rest` belongs to the address: brackets only in pairs, and not
/// the punctuation of the sentence around it.
fn address_len(rest: &str) -> usize {
    let mut open = Vec::new();
    let mut end = rest.len();
    for (i, c) in rest.char_indices() {
        if c == '(' {
            open.push(i);
        } else if c == ')' && open.pop().is_none() {
            end = i;
            break;
        }
    }
    if let Some(&unclosed) = open.first() {
        end = unclosed;
    }
    rest[..end]
        .trim_end_matches([
            '.', ',', ';', ':', '!', '?', '*', '\u{2026}', '\u{2019}', '\u{201D}', '\u{BB}', '\u{3001}', '\u{3002}',
            '\u{FF0C}',
        ])
        .len()
}

/// What to open for an address found in the text.
pub fn link_uri(text: &str) -> String {
    if has_scheme(text) {
        text.to_string()
    } else {
        format!("http://{text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_end_where_a_reader_would_say() {
        for (text, want) in [
            ("See https://example.com/docs.", &["https://example.com/docs"][..]),
            ("Open https://example.com/a, then", &["https://example.com/a"]),
            ("really https://example.com/a?!", &["https://example.com/a"]),
            ("**https://example.com/a**", &["https://example.com/a"]),
            ("https://example.com/a?b=1&c=2.5#d", &["https://example.com/a?b=1&c=2.5#d"]),
            ("https://example.com/", &["https://example.com/"]),
            ("https://en.wikipedia.org/wiki/Rust_(language)", &["https://en.wikipedia.org/wiki/Rust_(language)"]),
            ("(see https://e.org/Rust_(language).)", &["https://e.org/Rust_(language)"]),
            ("(https://a.example)(https://b.example/x)", &["https://a.example", "https://b.example/x"]),
            ("[docs](https://example.com/docs), ok", &["https://example.com/docs"]),
            ("https://example.com/f(x", &["https://example.com/f"]),
            ("\"url\": \"https://example.com/json\",", &["https://example.com/json"]),
            ("\u{2502}https://example.com/t\u{2502}", &["https://example.com/t"]),
            ("on ::1 (http://[::1]:8000/) ...", &["http://[::1]:8000/"]),
            ("http://[::1]", &["http://[::1]"]),
            ("nothing in https:// or http://... here", &[]),
        ] {
            let got: Vec<_> = find_urls(text).into_iter().map(|r| &text[r]).collect();
            assert_eq!(got, want, "{text}");
        }
    }

    #[test]
    fn local_servers_need_no_scheme() {
        for (text, want) in [
            ("listening on localhost:8080", &["localhost:8080"][..]),
            ("up at 127.0.0.1:3000/app, 0.0.0.0:80.", &["127.0.0.1:3000/app", "0.0.0.0:80"]),
            ("http://localhost:5173/", &["http://localhost:5173/"]),
            ("redis://localhost:6379 me@localhost:22", &[]),
            ("10.0.0.0:80 mylocalhost:80 localhost: 80", &[]),
        ] {
            let got: Vec<_> = find_urls(text).into_iter().map(|r| &text[r]).collect();
            assert_eq!(got, want, "{text}");
        }
        assert_eq!(link_uri("localhost:8080"), "http://localhost:8080");
        assert_eq!(link_uri("https://example.com"), "https://example.com");
    }
}
