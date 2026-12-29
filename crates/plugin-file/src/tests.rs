use std::io::Write;

use super::*;

/// A folder of its own for one test, empty.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cs-plugin-file-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A zip file with these entries; a name ending in `/` is a folder.
fn zip_of(file: &Path, entries: &[(&str, &[u8])]) {
    let mut writer = ZipWriter::new(File::create(file).unwrap());
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in entries {
        if name.ends_with('/') {
            writer.add_directory(*name, options).unwrap();
        } else {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
    }
    writer.finish().unwrap();
}

#[test]
fn a_folder_is_packed_and_unpacked_as_it_was() {
    let dir = folder("round");
    let from = dir.join("from");
    fs::create_dir_all(from.join("models/deep")).unwrap();
    fs::write(from.join(MANIFEST), "name = \"T\"\n").unwrap();
    fs::write(from.join("t.exe"), [1u8, 2, 3]).unwrap();
    fs::write(from.join("models/deep/m.bin"), vec![7u8; 100_000]).unwrap();
    let file = dir.join("t.csplugin");
    let packed = pack(&from, &file).unwrap();
    assert_eq!(
        packed,
        Packed {
            files: 3,
            bytes: 100_014
        }
    );
    assert_eq!(manifest(&file).unwrap(), "name = \"T\"\n");
    let to = dir.join("to");
    unpack(&file, &to).unwrap();
    assert_eq!(fs::read(to.join("t.exe")).unwrap(), [1, 2, 3]);
    assert_eq!(
        fs::read(to.join("models/deep/m.bin")).unwrap().len(),
        100_000
    );
    assert_eq!(
        fs::read_to_string(to.join(MANIFEST)).unwrap(),
        "name = \"T\"\n"
    );
    // The folder must not be there yet.
    assert!(unpack(&file, &to).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_without_a_manifest_is_no_plugin() {
    let dir = folder("none");
    let file = dir.join("a.csplugin");
    zip_of(&file, &[("t.exe", b"x"), ("sub/plugin.toml", b"name = 1")]);
    assert_eq!(manifest(&file).unwrap_err(), NO_MANIFEST);
    assert_eq!(unpack(&file, &dir.join("to")).unwrap_err(), NO_MANIFEST);
    assert!(!dir.join("to").exists());
    fs::write(&file, b"not a zip at all").unwrap();
    assert_eq!(manifest(&file).unwrap_err(), NOT_A_PLUGIN);
    assert_eq!(unpack(&file, &dir.join("to")).unwrap_err(), NOT_A_PLUGIN);
    assert!(
        pack(&dir, &dir.join("b.csplugin")).is_err(),
        "a folder without plugin.toml"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_name_that_climbs_out_is_refused_and_nothing_is_left() {
    assert_eq!(place("a/b.txt"), Some(PathBuf::from("a/b.txt")));
    assert_eq!(place("models/"), Some(PathBuf::from("models")));
    for name in [
        "../x",
        "a/../../x",
        "/x",
        "C:/x",
        "c:x",
        "a\\b",
        "",
        "a/./b",
        "a\nb",
        "a./b",
        "a /b",
        "b.txt.",
        "con",
        "sub/NUL.txt",
        "com1",
        "lpt9.bin",
    ] {
        assert_eq!(place(name), None, "{name:?}");
    }
    assert_eq!(place(&"a/".repeat(MAX_DEPTH + 1)), None);
    let dir = folder("climb");
    let file = dir.join("a.csplugin");
    zip_of(
        &file,
        &[(MANIFEST, b"x"), ("ok.txt", b"x"), ("../out.txt", b"x")],
    );
    assert!(unpack(&file, &dir.join("to")).is_err());
    assert!(!dir.join("to").exists(), "what was unpacked is removed");
    assert!(!dir.join("out.txt").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn folders_in_the_file_are_made() {
    let dir = folder("twice");
    let file = dir.join("a.csplugin");
    zip_of(
        &file,
        &[
            (MANIFEST, b"x"),
            ("a.txt", b"1"),
            ("sub/", b""),
            ("sub/a.txt", b"2"),
        ],
    );
    unpack(&file, &dir.join("ok")).unwrap();
    assert_eq!(fs::read(dir.join("ok/sub/a.txt")).unwrap(), b"2");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_with_too_many_entries_is_refused() {
    let dir = folder("many");
    let file = dir.join("a.csplugin");
    let mut writer = ZipWriter::new(File::create(&file).unwrap());
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file(MANIFEST, options).unwrap();
    for i in 0..MAX_ENTRIES {
        writer.start_file(format!("f{i}"), options).unwrap();
    }
    writer.finish().unwrap();
    let why = unpack(&file, &dir.join("to")).unwrap_err();
    assert!(why.contains("more than 10000 files"), "{why}");
    assert!(!dir.join("to").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_is_unpacked_is_counted_as_it_is_written() {
    let dir = folder("large");
    let file = dir.join("a.csplugin");
    // 300 bytes in all, however small they pack.
    zip_of(
        &file,
        &[
            (MANIFEST, &[b'x'; 100]),
            ("a.bin", &[0; 100]),
            ("b.bin", &[0; 100]),
        ],
    );
    let unpack_at = |max: u64, to: &str| {
        let to = dir.join(to);
        fs::create_dir(&to).unwrap();
        unpack_into(&mut open(&file).unwrap(), &to, max)
    };
    assert!(unpack_at(300, "fits").is_ok());
    let why = unpack_at(299, "over").unwrap_err();
    assert!(why.contains("more than 1 GB"), "{why}");
    // The file that went over is cut at the limit, not written out.
    let written: u64 = fs::read_dir(dir.join("over"))
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    assert!(written <= 300, "{written}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_link_in_the_file_is_refused() {
    let dir = folder("link");
    let file = dir.join("a.csplugin");
    let mut writer = ZipWriter::new(File::create(&file).unwrap());
    let options = SimpleFileOptions::default();
    writer.start_file(MANIFEST, options).unwrap();
    writer
        .add_symlink("out", "../../elsewhere", options)
        .unwrap();
    writer.finish().unwrap();
    let why = unpack(&file, &dir.join("to")).unwrap_err();
    assert!(why.contains("a link"), "{why}");
    assert!(!dir.join("to").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_entries_of_one_place_are_refused() {
    let dir = folder("same-place");
    let file = dir.join("a.csplugin");
    // On Windows names that differ in case only are one place.
    let second = if cfg!(windows) {
        "T.EXE"
    } else {
        "sub/../t.exe"
    };
    zip_of(
        &file,
        &[(MANIFEST, b"x"), ("t.exe", b"good"), (second, b"other")],
    );
    assert!(unpack(&file, &dir.join("to")).is_err());
    assert!(!dir.join("to").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_manifest_that_is_too_large_is_refused() {
    let dir = folder("manifest");
    let file = dir.join("a.csplugin");
    zip_of(&file, &[(MANIFEST, &vec![b'#'; MAX_MANIFEST as usize + 1])]);
    let why = manifest(&file).unwrap_err();
    assert!(why.contains("larger than 256 KB"), "{why}");
    zip_of(&file, &[(MANIFEST, &vec![b'#'; MAX_MANIFEST as usize])]);
    assert!(manifest(&file).is_ok());
    fs::remove_dir_all(dir).unwrap();
}
