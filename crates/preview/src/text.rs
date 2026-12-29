//! Finding pieces of text in a text as a search compares them.

use core_protocol::message::MarkTerm;
use media_db::fold_char;

/// Where `piece` is in the line, as byte ranges of the line.
pub fn found_in(
    line: &str,
    piece: &str,
    keep_case: bool,
    keep_accents: bool,
) -> Vec<(usize, usize)> {
    // The line as it is compared, and for each of its bytes the place of
    // the character it came from.
    let mut compared = String::with_capacity(line.len());
    let mut places: Vec<(usize, usize)> = Vec::with_capacity(line.len());
    for (at, c) in line.char_indices() {
        if c.is_whitespace() {
            if !compared.ends_with(' ') {
                compared.push(' ');
            }
        } else {
            fold_char(c, keep_case, keep_accents, &mut compared);
        }
        places.resize(compared.len(), (at, at + c.len_utf8()));
    }
    compared
        .match_indices(piece)
        .map(|(at, found)| (places[at].0, places[at + found.len() - 1].1))
        .collect()
}

/// Sorted ranges with those that touch or overlap made one.
pub fn apart(sorted: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (start, end) in sorted {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Where any of the pieces is in the text, in order and apart.
pub fn places(text: &str, terms: &[MarkTerm]) -> Vec<(usize, usize)> {
    let mut found: Vec<(usize, usize)> = terms
        .iter()
        .filter(|t| !t.text.is_empty())
        .flat_map(|t| found_in(text, &t.text, t.case, t.accents))
        .collect();
    found.sort_unstable();
    apart(found)
}

/// The pieces, each cut into its words.
pub fn words(terms: &[MarkTerm]) -> Vec<MarkTerm> {
    terms
        .iter()
        .flat_map(|t| {
            t.text
                .split(' ')
                .filter(|w| !w.is_empty())
                .map(|w| MarkTerm {
                    text: w.to_owned(),
                    ..t.clone()
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(text: &str, case: bool, accents: bool) -> MarkTerm {
        MarkTerm {
            text: text.into(),
            case,
            accents,
        }
    }

    #[test]
    fn pieces_are_found_across_line_breaks_and_with_their_accents() {
        let text = "Reçu  no.\nInvoice\n2048";
        let cut = |terms: &[MarkTerm]| -> Vec<&str> {
            let places = places(text, terms);
            places.into_iter().map(|(a, b)| &text[a..b]).collect()
        };
        assert_eq!(cut(&[term("recu", false, false)]), ["Reçu"]);
        assert_eq!(cut(&[term("invoice 2048", false, true)]), ["Invoice\n2048"]);
        assert!(cut(&[term("recu", false, true)]).is_empty());
        assert!(cut(&[term("invoice", true, false)]).is_empty());
        assert!(cut(&[term("", false, false)]).is_empty());
        assert_eq!(
            cut(&[term("rec", false, false), term("ecu", false, false)]),
            ["Reçu"]
        );
    }

    #[test]
    fn a_phrase_is_cut_into_its_words() {
        let words = words(&[term("invoice 2048", true, false)]);
        assert_eq!(
            words,
            [term("invoice", true, false), term("2048", true, false)]
        );
    }
}
