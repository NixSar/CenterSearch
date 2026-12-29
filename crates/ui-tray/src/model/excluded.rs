//! The list of the excluded folders of a location, as it is shown before the
//! service has confirmed it.

/// Whether the paths of the location with this top folder are Windows paths.
fn is_windows(top: &str) -> bool {
    !top.starts_with('/')
}

fn parts(path: &str, windows: bool) -> Vec<&str> {
    path.split(|c| c == '/' || (windows && c == '\\'))
        .filter(|part| !part.is_empty())
        .collect()
}

/// Whether `inner` is `outer` or lies inside it.
fn holds(outer: &[&str], inner: &[&str], windows: bool) -> bool {
    let same = |(a, b): (&&str, &&str)| a == b || windows && a.to_lowercase() == b.to_lowercase();
    outer.len() <= inner.len() && outer.iter().zip(inner).all(same)
}

/// Where the folder `path` lies below `top`; `None` when it is not inside it.
pub(super) fn below(path: &str, top: &str) -> Option<String> {
    let windows = is_windows(top);
    let (path, top) = (parts(path, windows), parts(top, windows));
    let inside = holds(&top, &path, windows) && path.len() > top.len();
    inside.then(|| path[top.len()..].join(if windows { "\\" } else { "/" }))
}

/// Adds `folder` to the list. Of two folders, one inside the other, the outer
/// one is kept.
pub(super) fn add(folders: &mut Vec<String>, folder: String, top: &str) {
    let windows = is_windows(top);
    let new = parts(&folder, windows);
    if folders
        .iter()
        .any(|f| holds(&parts(f, windows), &new, windows))
    {
        return;
    }
    folders.retain(|f| !holds(&new, &parts(f, windows), windows));
    folders.push(folder);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_named_from_the_top_folder_of_its_location() {
        let of = |path: &str, top: &str| below(path, top);
        assert_eq!(of(r"E:\Work\old", r"E:\").as_deref(), Some(r"Work\old"));
        assert_eq!(of(r"e:\work\old", r"E:\Work").as_deref(), Some("old"));
        assert_eq!(of(r"\\nas\a\b", r"\\nas\a").as_deref(), Some("b"));
        assert_eq!(of("/data/a/b", "/data").as_deref(), Some("a/b"));
        for (path, top) in [
            (r"E:\", r"E:\"),
            (r"F:\old", r"E:\"),
            (r"E:\Workshop", r"E:\Work"),
            ("/Data/a", "/data"),
        ] {
            assert_eq!(of(path, top), None, "{path}");
        }
    }

    #[test]
    fn a_folder_takes_the_place_of_those_inside_it() {
        let mut list = vec![r"a\b".to_owned(), "c".into(), r"a\d".into()];
        add(&mut list, r"C\x".into(), r"E:\");
        assert_eq!(list, [r"a\b", "c", r"a\d"]);
        add(&mut list, "a".into(), r"E:\");
        assert_eq!(list, ["c", "a"]);
        let mut list = vec!["a".to_owned()];
        add(&mut list, "A".into(), "/data");
        assert_eq!(list, ["a", "A"]);
    }
}
