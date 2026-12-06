//! Links to the app: `bloom://item/<id>`, `bloom://play/<id>`,
//! `bloom://search?q=<text>` and `bloom://home`. A link may name its
//! server (`?server=<id>`), so a link of another server is not asked of
//! this one.
//!
//! A link comes from outside the app (a web page, a note, a script): only
//! these forms are read, an id must have the form of an id of the server,
//! and nothing else of the link reaches a request.

use crate::brand;

/// The longest link the app reads, and the longest search text.
const MAX_LINK: usize = 2048;
const MAX_QUERY: usize = 200;

/// Where a link leads.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Home,
    /// The page of an item.
    Item(String),
    /// Play an item; a series plays its next episode.
    Play(String),
    Search(String),
}

/// A link, as the app read it.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub target: Target,
    /// The server the link is for, when it says so.
    pub server: Option<String>,
}

/// An id of the server: 32 hex digits, with or without the dashes of a
/// GUID. Returns it without dashes, in lower case.
fn id(text: &str) -> Option<String> {
    let plain = text.replace('-', "").to_ascii_lowercase();
    // The id of all zeros is the root folder of the server, not an item.
    (plain.len() == 32 && plain.bytes().all(|b| b.is_ascii_hexdigit()) && plain.bytes().any(|b| b != b'0'))
        .then_some(plain)
}

/// Reads the `%XX` of a URL; a `+` is a space when `plus` is set (a query).
fn decode(text: &str, plus: bool) -> String {
    let bytes = text.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() && hex(bytes[i + 1]).is_some() && hex(bytes[i + 2]).is_some() => {
                out.push(hex(bytes[i + 1]).unwrap() << 4 | hex(bytes[i + 2]).unwrap());
                i += 2;
            }
            b'+' if plus => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The text of a search: no control characters, cut at `MAX_QUERY`.
fn query_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(MAX_QUERY).collect::<String>().trim().to_string()
}

/// Reads a link. None for a link of another scheme or another form.
pub fn parse(url: &str) -> Option<Link> {
    if url.len() > MAX_LINK {
        return None;
    }
    let (scheme, rest) = url.trim().split_once(':')?;
    if !scheme.eq_ignore_ascii_case(brand::FOLDER) {
        return None;
    }
    let rest = rest.split('#').next().unwrap_or_default();
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut parts = path.split('/').filter(|part| !part.is_empty());
    let (kind, arg, more) = (parts.next()?.to_ascii_lowercase(), parts.next(), parts.next());
    let value = |key: &str| {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| decode(value, true))
    };
    if more.is_some() {
        return None;
    }
    let target = match (kind.as_str(), arg) {
        ("home", None) => Target::Home,
        ("item", Some(arg)) => Target::Item(id(arg)?),
        ("play", Some(arg)) => Target::Play(id(arg)?),
        ("search", arg) => Target::Search(query_text(&match arg {
            Some(arg) => decode(arg, false),
            None => value("q").unwrap_or_default(),
        })),
        _ => return None,
    };
    // A server id that is not one is no link, not a link for any server.
    let server = match value("server") {
        Some(server) => Some(id(&server)?),
        None => None,
    };
    Some(Link { target, server })
}

/// The link of an item's page on a server.
pub fn item_url(item_id: &str, server_id: &str) -> String {
    let server = id(server_id).map(|server| format!("?server={server}")).unwrap_or_default();
    format!("{}://item/{item_id}{server}", brand::FOLDER)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "87d1696c2ba27c7e2b035666e81e6e1f";

    fn target(url: &str) -> Option<Target> {
        parse(url).map(|link| link.target)
    }

    #[test]
    fn the_four_forms_are_read() {
        assert_eq!(target("bloom://home"), Some(Target::Home));
        assert_eq!(target("bloom://home/"), Some(Target::Home));
        assert_eq!(target(&format!("bloom://item/{ID}")), Some(Target::Item(ID.into())));
        assert_eq!(target(&format!("BLOOM://Item/{}", ID.to_uppercase())), Some(Target::Item(ID.into())));
        assert_eq!(
            target("bloom://play/87d1696c-2ba2-7c7e-2b03-5666e81e6e1f"),
            Some(Target::Play(ID.into()))
        );
        // Without the slashes too, as some launchers write it.
        assert_eq!(target(&format!("bloom:item/{ID}")), Some(Target::Item(ID.into())));
        assert_eq!(target("bloom://search?q=night+desk%21"), Some(Target::Search("night desk!".into())));
        assert_eq!(target("bloom://search/the%20long%20run"), Some(Target::Search("the long run".into())));
        assert_eq!(target("bloom://search"), Some(Target::Search(String::new())));
        assert_eq!(target("bloom://search?q=caf%C3%A9"), Some(Target::Search("café".into())));
    }

    #[test]
    fn a_link_may_name_its_server() {
        let url = item_url(ID, "0123456789abcdef0123456789abcdef");
        assert_eq!(url, format!("bloom://item/{ID}?server=0123456789abcdef0123456789abcdef"));
        assert_eq!(
            parse(&url),
            Some(Link { target: Target::Item(ID.into()), server: Some("0123456789abcdef0123456789abcdef".into()) })
        );
        assert_eq!(parse("bloom://home").unwrap().server, None);
        assert_eq!(parse("bloom://home?server=nope"), None);
        // A server with no id of that form gives a link with no server.
        assert_eq!(item_url(ID, "mock"), format!("bloom://item/{ID}"));
    }

    #[test]
    fn anything_else_is_no_link() {
        for url in [
            "",
            "bloom",
            "bloom://",
            "bloom://item",
            "bloom://item/",
            "bloom://item/abc",
            "bloom://item/00000000000000000000000000000000",
            "bloom://item/../../System/Shutdown",
            "bloom://item/87d1696c2ba27c7e2b035666e81e6e1f/extra",
            "bloom://item/87d1696c2ba27c7e2b035666e81e6e1g",
            "bloom://item/87d1696c2ba27c7e2b035666e81e6e1f%2F..",
            "bloom://play",
            "bloom://home/x",
            "bloom://settings",
            "bloom://signout",
            "https://example.com/item/87d1696c2ba27c7e2b035666e81e6e1f",
            "jellyfin://item/87d1696c2ba27c7e2b035666e81e6e1f",
        ] {
            assert_eq!(parse(url), None, "{url}");
        }
        assert_eq!(parse(&format!("bloom://search?q={}", "a".repeat(3000))), None);
    }

    #[test]
    fn a_search_text_is_cut_and_has_no_control_characters() {
        let long = format!("bloom://search?q={}", "a".repeat(500));
        assert_eq!(target(&long), Some(Target::Search("a".repeat(200))));
        assert_eq!(target("bloom://search?q=a%00b%0Ac%1B"), Some(Target::Search("abc".into())));
        // A broken escape stays as text; bytes that are not UTF-8 do not panic.
        assert_eq!(target("bloom://search?q=100%"), Some(Target::Search("100%".into())));
        assert_eq!(target("bloom://search?q=%zz%4"), Some(Target::Search("%zz%4".into())));
        assert!(matches!(target("bloom://search?q=%ff%fe"), Some(Target::Search(_))));
    }
}
