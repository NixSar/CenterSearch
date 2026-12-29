//! What the installer says.

use std::path::Path;

/// A choice of the installation and what it means.
pub const ADMINISTRATOR_RIGHTS: (&str, &str) = (
    "Install with administrator rights",
    "Finds all files on all drives by name, including other users' files. Starts with the \
     computer, so paired computers can search it even when nobody is signed in. An \
     administrator must confirm the installation.",
);
pub const USER_RIGHTS: (&str, &str) = (
    "Install with user rights",
    "Finds only the files your account can open. Runs only while you are signed in, so paired \
     computers can search it only then. No administrator needed.",
);
pub const QUESTION: &str = "How do you want to install CenterSearch?";
pub const WARNING: &str = "This deletes your current index and its settings. Everything will be \
                           indexed again. Continue?";
pub const AS_ROOT: &str =
    "CenterSearch is installed for your own account. Start the installer without root.";
pub(super) const NO_FILES: &str = "The files of CenterSearch are not beside the installer. \
                                   Unpack the whole archive and start the installer from its \
                                   folder.";

/// Said when the text to be kept could not be opened after the removal.
pub(super) fn keys_stay(why: &str) -> String {
    format!(
        "Nothing was removed. The key of the text read from your files could not be kept: {why}. Remove \
         CenterSearch with its index, or try again."
    )
}

/// What the system lacks that CenterSearch uses.
pub fn missing() -> Vec<&'static str> {
    let there = |name: &str| {
        let places = ["/usr/bin", "/bin"];
        places.iter().any(|p| Path::new(p).join(name).exists())
    };
    let mut missing = Vec::new();
    if !there("fusermount3") {
        missing.push(
            "The package fuse3 is not installed. Network folders with a password can be added only once it is.",
        );
    }
    if !there("curl") {
        missing.push("curl is not installed. CenterSearch can check for updates only once it is.");
    }
    missing
}
