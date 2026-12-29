//! Web pages to text: what a browser shows, without looks.

use encoding_rs::Encoding;
use pictures::encoding;

use crate::text::Text;

/// The encoding a page names is looked for in this much of it.
const HEAD: usize = 4 * 1024;

/// The characters of a page; `None` when it is no text.
pub fn decode(bytes: &[u8]) -> Option<String> {
    let named = named_encoding(&bytes[..bytes.len().min(HEAD)])
        .filter(|_| Encoding::for_bom(bytes).is_none() && !bytes.contains(&0));
    match named {
        // Many pages are UTF-8 whatever they say.
        Some(encoding) if std::str::from_utf8(bytes).is_err() => {
            Some(encoding.decode_without_bom_handling(bytes).0.into_owned())
        }
        _ => encoding::decode(bytes, false),
    }
}

fn named_encoding(head: &[u8]) -> Option<&'static Encoding> {
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    let mut names = head.match_indices("charset=").map(|(at, name)| {
        let rest = head[at + name.len()..].trim_start_matches(['"', '\'', ' ']);
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "-_:.".contains(c)));
        &rest[..end.unwrap_or(rest.len())]
    });
    names.find_map(|name| Encoding::for_label(name.as_bytes()))
}

/// Tags inside a line; every other ends it.
const INSIDE_LINE: [&str; 38] = [
    "a", "abbr", "acronym", "b", "bdi", "bdo", "big", "cite", "code", "data", "del", "dfn", "em",
    "font", "i", "img", "ins", "kbd", "label", "mark", "nobr", "q", "rp", "rt", "ruby", "s",
    "samp", "small", "span", "strike", "strong", "sub", "sup", "time", "tt", "u", "var", "wbr",
];

pub fn write(page: &str, text: &mut Text) {
    let mut rest = page;
    // Inside `pre` spaces and line ends count.
    let mut kept = 0u32;
    while !rest.is_empty() && !text.cut {
        let at = rest.find('<').unwrap_or(rest.len());
        words(&rest[..at], kept > 0, text);
        rest = &rest[at..];
        if rest.is_empty() {
            break;
        }
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
            continue;
        }
        let Some(tag) = Tag::at(rest) else {
            words("<", kept > 0, text);
            rest = &rest[1..];
            continue;
        };
        rest = &rest[tag.length..];
        match tag.name.as_str() {
            "script" | "style" if !tag.end => rest = after(rest, &tag.name),
            "br" => text.add("\n"),
            "td" | "th" => {
                if !tag.end && !text.text.is_empty() && !text.text.ends_with(['\n', '\t']) {
                    text.add("\t");
                }
            }
            "img" => {
                if let Some(alt) = attribute(tag.inside, "alt") {
                    words(alt, false, text);
                }
            }
            name if INSIDE_LINE.contains(&name) => {}
            name => {
                if name == "pre" {
                    kept = if tag.end {
                        kept.saturating_sub(1)
                    } else {
                        kept + 1
                    };
                }
                text.end_line();
            }
        }
    }
}

struct Tag<'a> {
    /// In small letters.
    name: String,
    /// `</name>`.
    end: bool,
    /// What follows the name.
    inside: &'a str,
    length: usize,
}

impl<'a> Tag<'a> {
    /// The tag `rest` begins with, or `None` when its `<` is only a sign.
    fn at(rest: &'a str) -> Option<Self> {
        let body = &rest[1..];
        let end = body.starts_with('/');
        let named = body.trim_start_matches('/');
        if !named.starts_with(|c: char| c.is_ascii_alphabetic() || c == '!' || c == '?') {
            return None;
        }
        let from = rest.len() - named.len();
        let name = named.find(|c: char| c.is_whitespace() || c == '>' || c == '/');
        let name = from + name.unwrap_or(named.len());
        // A `>` in quotes, after a `=`, ends nothing.
        let (mut quote, mut before) = (None, ' ');
        let close = rest[name..].char_indices().find(|(_, c)| {
            match quote {
                Some(q) if *c == q => quote = None,
                Some(_) => return false,
                None if *c == '>' => return true,
                None if before == '=' && matches!(c, '"' | '\'') => quote = Some(*c),
                None => {}
            }
            if !c.is_whitespace() {
                before = *c;
            }
            false
        });
        let (inside, length) = match close {
            Some((at, _)) => (&rest[name..name + at], name + at + 1),
            // Never closed: only its name is taken for a tag.
            None => ("", name),
        };
        Some(Self {
            name: rest[from..name].to_ascii_lowercase(),
            end,
            inside,
            length,
        })
    }
}

/// What follows the end of an element whose contents are no text.
fn after<'a>(rest: &'a str, name: &str) -> &'a str {
    let is_end = |at: usize| {
        let named = rest.as_bytes().get(at + 2..at + 2 + name.len());
        named.is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()))
    };
    let end = rest.match_indices("</").find(|(at, _)| is_end(*at));
    end.map_or("", |(at, _)| &rest[at..])
}

fn attribute<'a>(inside: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = inside;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        let end = rest.find(|c: char| c.is_whitespace() || c == '=')?;
        let (key, after) = rest.split_at(end);
        let Some(value) = after.trim_start().strip_prefix('=') else {
            rest = after;
            continue;
        };
        let value = value.trim_start();
        let (value, after) = match value.chars().next()? {
            q @ ('"' | '\'') => value[1..].split_once(q)?,
            _ => value.split_at(value.find(char::is_whitespace).unwrap_or(value.len())),
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
        rest = after;
    }
}

/// Adds text between two tags. Outside `pre` any space is one space.
fn words(raw: &str, kept: bool, text: &mut Text) {
    let decoded = characters(raw);
    if kept {
        return text.lines(&decoded);
    }
    let is_space = |c: char| c.is_ascii_whitespace();
    let mut first = true;
    for word in decoded.split(is_space) {
        if !first && !text.text.is_empty() && !text.text.ends_with([' ', '\n', '\t']) {
            text.add(" ");
        }
        first = false;
        text.lines(word);
    }
}

/// `&amp;`, `&#233;` and the like as the characters they stand for.
fn characters(raw: &str) -> std::borrow::Cow<'_, str> {
    if !raw.contains('&') {
        return raw.into();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'));
        let (name, after) = rest.split_at(end.unwrap_or(rest.len()));
        match character(name) {
            // It joins or parts nothing a reader sees.
            Some('\u{ad}') => {}
            Some(c) => out.push(c),
            None => {
                out.push('&');
                continue;
            }
        }
        rest = after.strip_prefix(';').unwrap_or(after);
    }
    out.push_str(rest);
    out.into()
}

fn character(name: &str) -> Option<char> {
    let Some(number) = name.strip_prefix('#') else {
        if name == "apos" {
            return Some('\'');
        }
        let at = NAMES.binary_search_by_key(&name, |(name, _)| name).ok()?;
        return char::from_u32(NAMES[at].1);
    };
    let number = match number.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => number.parse().ok()?,
    };
    match number {
        // Pages of old mean the Windows characters.
        0x80..=0x9F => {
            let byte = [number as u8];
            let (c, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(&byte);
            c.chars().next()
        }
        _ => char::from_u32(number),
    }
}

/// The names of characters, in the order of their bytes.
#[rustfmt::skip]
const NAMES: [(&str, u32); 252] = [
    ("AElig", 0xc6), ("Aacute", 0xc1), ("Acirc", 0xc2), ("Agrave", 0xc0), ("Alpha", 0x391),
    ("Aring", 0xc5), ("Atilde", 0xc3), ("Auml", 0xc4), ("Beta", 0x392), ("Ccedil", 0xc7),
    ("Chi", 0x3a7), ("Dagger", 0x2021), ("Delta", 0x394), ("ETH", 0xd0), ("Eacute", 0xc9),
    ("Ecirc", 0xca), ("Egrave", 0xc8), ("Epsilon", 0x395), ("Eta", 0x397), ("Euml", 0xcb),
    ("Gamma", 0x393), ("Iacute", 0xcd), ("Icirc", 0xce), ("Igrave", 0xcc), ("Iota", 0x399),
    ("Iuml", 0xcf), ("Kappa", 0x39a), ("Lambda", 0x39b), ("Mu", 0x39c), ("Ntilde", 0xd1),
    ("Nu", 0x39d), ("OElig", 0x152), ("Oacute", 0xd3), ("Ocirc", 0xd4), ("Ograve", 0xd2),
    ("Omega", 0x3a9), ("Omicron", 0x39f), ("Oslash", 0xd8), ("Otilde", 0xd5), ("Ouml", 0xd6),
    ("Phi", 0x3a6), ("Pi", 0x3a0), ("Prime", 0x2033), ("Psi", 0x3a8), ("Rho", 0x3a1),
    ("Scaron", 0x160), ("Sigma", 0x3a3), ("THORN", 0xde), ("Tau", 0x3a4), ("Theta", 0x398),
    ("Uacute", 0xda), ("Ucirc", 0xdb), ("Ugrave", 0xd9), ("Upsilon", 0x3a5), ("Uuml", 0xdc),
    ("Xi", 0x39e), ("Yacute", 0xdd), ("Yuml", 0x178), ("Zeta", 0x396), ("aacute", 0xe1),
    ("acirc", 0xe2), ("acute", 0xb4), ("aelig", 0xe6), ("agrave", 0xe0), ("alefsym", 0x2135),
    ("alpha", 0x3b1), ("amp", 0x26), ("and", 0x2227), ("ang", 0x2220), ("aring", 0xe5),
    ("asymp", 0x2248), ("atilde", 0xe3), ("auml", 0xe4), ("bdquo", 0x201e), ("beta", 0x3b2),
    ("brvbar", 0xa6), ("bull", 0x2022), ("cap", 0x2229), ("ccedil", 0xe7), ("cedil", 0xb8),
    ("cent", 0xa2), ("chi", 0x3c7), ("circ", 0x2c6), ("clubs", 0x2663), ("cong", 0x2245),
    ("copy", 0xa9), ("crarr", 0x21b5), ("cup", 0x222a), ("curren", 0xa4), ("dArr", 0x21d3),
    ("dagger", 0x2020), ("darr", 0x2193), ("deg", 0xb0), ("delta", 0x3b4), ("diams", 0x2666),
    ("divide", 0xf7), ("eacute", 0xe9), ("ecirc", 0xea), ("egrave", 0xe8), ("empty", 0x2205),
    ("emsp", 0x2003), ("ensp", 0x2002), ("epsilon", 0x3b5), ("equiv", 0x2261), ("eta", 0x3b7),
    ("eth", 0xf0), ("euml", 0xeb), ("euro", 0x20ac), ("exist", 0x2203), ("fnof", 0x192),
    ("forall", 0x2200), ("frac12", 0xbd), ("frac14", 0xbc), ("frac34", 0xbe), ("frasl", 0x2044),
    ("gamma", 0x3b3), ("ge", 0x2265), ("gt", 0x3e), ("hArr", 0x21d4), ("harr", 0x2194),
    ("hearts", 0x2665), ("hellip", 0x2026), ("iacute", 0xed), ("icirc", 0xee), ("iexcl", 0xa1),
    ("igrave", 0xec), ("image", 0x2111), ("infin", 0x221e), ("int", 0x222b), ("iota", 0x3b9),
    ("iquest", 0xbf), ("isin", 0x2208), ("iuml", 0xef), ("kappa", 0x3ba), ("lArr", 0x21d0),
    ("lambda", 0x3bb), ("lang", 0x2329), ("laquo", 0xab), ("larr", 0x2190), ("lceil", 0x2308),
    ("ldquo", 0x201c), ("le", 0x2264), ("lfloor", 0x230a), ("lowast", 0x2217), ("loz", 0x25ca),
    ("lrm", 0x200e), ("lsaquo", 0x2039), ("lsquo", 0x2018), ("lt", 0x3c), ("macr", 0xaf),
    ("mdash", 0x2014), ("micro", 0xb5), ("middot", 0xb7), ("minus", 0x2212), ("mu", 0x3bc),
    ("nabla", 0x2207), ("nbsp", 0xa0), ("ndash", 0x2013), ("ne", 0x2260), ("ni", 0x220b),
    ("not", 0xac), ("notin", 0x2209), ("nsub", 0x2284), ("ntilde", 0xf1), ("nu", 0x3bd),
    ("oacute", 0xf3), ("ocirc", 0xf4), ("oelig", 0x153), ("ograve", 0xf2), ("oline", 0x203e),
    ("omega", 0x3c9), ("omicron", 0x3bf), ("oplus", 0x2295), ("or", 0x2228), ("ordf", 0xaa),
    ("ordm", 0xba), ("oslash", 0xf8), ("otilde", 0xf5), ("otimes", 0x2297), ("ouml", 0xf6),
    ("para", 0xb6), ("part", 0x2202), ("permil", 0x2030), ("perp", 0x22a5), ("phi", 0x3c6),
    ("pi", 0x3c0), ("piv", 0x3d6), ("plusmn", 0xb1), ("pound", 0xa3), ("prime", 0x2032),
    ("prod", 0x220f), ("prop", 0x221d), ("psi", 0x3c8), ("quot", 0x22), ("rArr", 0x21d2),
    ("radic", 0x221a), ("rang", 0x232a), ("raquo", 0xbb), ("rarr", 0x2192), ("rceil", 0x2309),
    ("rdquo", 0x201d), ("real", 0x211c), ("reg", 0xae), ("rfloor", 0x230b), ("rho", 0x3c1),
    ("rlm", 0x200f), ("rsaquo", 0x203a), ("rsquo", 0x2019), ("sbquo", 0x201a), ("scaron", 0x161),
    ("sdot", 0x22c5), ("sect", 0xa7), ("shy", 0xad), ("sigma", 0x3c3), ("sigmaf", 0x3c2),
    ("sim", 0x223c), ("spades", 0x2660), ("sub", 0x2282), ("sube", 0x2286), ("sum", 0x2211),
    ("sup", 0x2283), ("sup1", 0xb9), ("sup2", 0xb2), ("sup3", 0xb3), ("supe", 0x2287),
    ("szlig", 0xdf), ("tau", 0x3c4), ("there4", 0x2234), ("theta", 0x3b8), ("thetasym", 0x3d1),
    ("thinsp", 0x2009), ("thorn", 0xfe), ("tilde", 0x2dc), ("times", 0xd7), ("trade", 0x2122),
    ("uArr", 0x21d1), ("uacute", 0xfa), ("uarr", 0x2191), ("ucirc", 0xfb), ("ugrave", 0xf9),
    ("uml", 0xa8), ("upsih", 0x3d2), ("upsilon", 0x3c5), ("uuml", 0xfc), ("weierp", 0x2118),
    ("xi", 0x3be), ("yacute", 0xfd), ("yen", 0xa5), ("yuml", 0xff), ("zeta", 0x3b6),
    ("zwj", 0x200d), ("zwnj", 0x200c),
];
