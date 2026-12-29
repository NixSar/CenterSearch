//! Where the tests keep their files: `target/test-files` in the project,
//! or the folders set in `.cargo/config.toml` (docs/building.md).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn project() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("this crate is in tests/folders")
}

/// The folder of all tests. One that is set and missing fails the test.
pub fn small() -> &'static Path {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER.get_or_init(|| match option_env!("CENTERSEARCH_TEST_DIR") {
        Some(set) => {
            let set = PathBuf::from(set);
            assert!(set.is_dir(), "test folder {} is missing", set.display());
            set
        }
        None => {
            let own = project().join("target").join("test-files");
            std::fs::create_dir_all(&own).expect("make the test folder");
            own
        }
    })
}

/// The folder of the tests that make very many files; the same as
/// [`small`] when none is set.
pub fn large() -> &'static Path {
    match option_env!("CENTERSEARCH_LARGE_TEST_DIR") {
        Some(set) => Path::new(set),
        None => small(),
    }
}

/// The file with the OCR models, as `packaging/fetch.sh` puts it.
pub fn ocr_models() -> PathBuf {
    match option_env!("CENTERSEARCH_OCR_MODELS") {
        Some(set) => PathBuf::from(set),
        None => project().join("third_party").join("pp-ocrv5-mobile.csocr"),
    }
}
