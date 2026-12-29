//! Documents that are previewed as the text stored of them.

/// A file with one of these extensions, in any letter case, holds text that
/// its bytes do not show as they are.
pub const DOCUMENT_EXTENSIONS: [&str; 29] = [
    "doc", "docx", "docm", "dot", "dotx", "dotm", "rtf", "xls", "xlsx", "xlsm", "xlsb", "xltx",
    "xltm", "ppt", "pptx", "pptm", "pps", "ppsx", "ppsm", "pot", "potx", "potm", "odt", "ott",
    "ods", "ots", "odp", "otp", "epub",
];

/// Whether a file with this extension, in small letters, is one.
pub fn is_document(extension: &str) -> bool {
    DOCUMENT_EXTENSIONS.contains(&extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every file the Documents plugin reads is previewed: drawn, shown as
    /// the text its bytes are, or as the text stored of it.
    #[test]
    fn every_ending_the_plugin_reads_is_previewed() {
        let toml = include_str!("../../documents/plugin.toml");
        let (_, list) = toml.split_once("endings = [").unwrap();
        let (list, _) = list.split_once(']').unwrap();
        let read: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        let own = [
            "pdf", "htm", "html", "xhtml", "txt", "md", "markdown", "csv",
        ];
        for ending in &read {
            assert!(is_document(ending) != own.contains(ending), "{ending}");
        }
        assert_eq!(read.len(), DOCUMENT_EXTENSIONS.len() + own.len());
    }
}
