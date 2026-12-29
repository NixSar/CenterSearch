use super::*;

#[test]
fn the_kinds_of_file_handed_over_are_known_in_any_case() {
    for (name, ext) in [
        ("a.jpg", "jpg"),
        ("a.JPEG", "jpeg"),
        ("holiday.Png", "png"),
        ("x.webp", "webp"),
        ("x.bmp", "bmp"),
        ("x.gif", "gif"),
        ("scan.TIF", "tif"),
        ("scan.tiff", "tiff"),
        ("two.dots.png", "png"),
        ("photo.AVIF", "avif"),
        ("photo.heic", "heic"),
        ("DSC0001.ARW", "arw"),
        ("scan.PDF", "pdf"),
    ] {
        assert_eq!(image_extension(name), Some(ext), "{name}");
    }
}

#[test]
fn other_names_are_no_images() {
    for name in [
        "a.txt", "jpg", ".png", "a.png ", "a.", "", "a.jpgx", "a.svg", "a.docx",
    ] {
        assert_eq!(image_extension(name), None, "{name:?}");
    }
}

#[test]
fn a_path_belongs_to_the_added_folder_it_is_under() {
    let folders = vec!["/photos".to_string(), "/scans/".to_string()];
    assert_eq!(folder_of("/photos/a.png", &folders), Some("/photos"));
    assert_eq!(folder_of("/scans/2026/a.png", &folders), Some("/scans/"));
    assert_eq!(folder_of("/photos2/a.png", &folders), None);
    assert_eq!(folder_of("/photos", &folders), None);
    assert_eq!(folder_of("/other/a.png", &folders), None);
    assert_eq!(folder_of("/photos/a.png", &[]), None);
}

#[test]
fn of_two_added_folders_one_inside_the_other_the_inner_one_has_the_path() {
    let folders = vec!["/home".to_string(), "/home/b/photos".to_string()];
    assert_eq!(
        folder_of("/home/b/photos/a.png", &folders),
        Some("/home/b/photos")
    );
    assert_eq!(folder_of("/home/b/a.png", &folders), Some("/home"));
}

#[test]
fn the_name_is_what_follows_the_last_separator() {
    assert_eq!(name_of("/photos/a.png"), "a.png");
    assert_eq!(name_of("a.png"), "a.png");
    if cfg!(windows) {
        assert_eq!(name_of(r"C:\photos\a.png"), "a.png");
    } else {
        assert_eq!(name_of(r"/photos/a\b.png"), r"a\b.png");
    }
}
