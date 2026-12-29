//! Turns the text typed in the search window into a search of the index.
//!
//! - [`parse`] reads the search term into a [`Query`], or says which word
//!   is wrong.
//! - [`search`] runs a query against the index and returns the rows asked
//!   for.
//!
//! Syntax: words separated by spaces all match, in
//! any order, anywhere in the name, case ignored; `"..."` exact text with
//! spaces; `a | b` or; `!a` not; `*` and `?` wildcards matching the whole
//! name; words holding `\` or `/` match the full path. Filters are listed in [`FILTERS`], one row each.

mod dates;
mod filters;
mod glob;
mod parse;
mod search;
mod size;

pub use filters::{FILTERS, Filter, Needs};
pub use parse::{
    Clock, InText, ParseError, Query, SHORTCUT_DEPTH, SHORTCUT_TEXT, TextTerm, parse,
    parse_with_shortcuts, same_keyword,
};
pub use search::{Options, TextFound, search, search_until, search_with};
