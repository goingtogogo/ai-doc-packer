//! Unpacking `llama-server` from tiny made-up archives.

use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{EntryType, Header};

use super::*;

const SCRIPT: &[u8] = b"#!/bin/sh\n";

/// One entry of an archive: what it is, its name, and its content or where it leads.
type Entry<'a> = (EntryType, &'a str, &'a [u8]);

const PROGRAM: Entry = (EntryType::Regular, "llama-b10964/llama-server", SCRIPT);
const LICENCE: Entry = (EntryType::Regular, "llama-b10964/LICENSE", b"MIT");

fn packed(entries: &[Entry]) -> Vec<u8> {
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (kind, name, content) in entries {
        let mut header = Header::new_gnu();
        // Straight into the field: the crate's own way refuses the names of an attack.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(*kind);
        header.set_mode(0o755);
        let is_file = *kind == EntryType::Regular;
        if !is_file {
            header.as_old_mut().linkname[..content.len()].copy_from_slice(content);
        }
        let data = if is_file { *content } else { b"" };
        header.set_size(data.len() as u64);
        header.set_cksum();
        archive.append(&header, data).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

/// A setup with `content` as the archive the app downloaded.
fn with_archive(content: &[u8]) -> (Setup, ModelFile) {
    let setup = Setup::new();
    let path = setup.folders.downloads.join("program.tar.gz");
    fs::write(&path, content).unwrap();
    let archive = ModelFile {
        name: "program.tar.gz".to_string(),
        url: NO_SERVER.to_string(),
        size: content.len() as u64,
        sha256: sha256_of(&path, &GO_ON).unwrap(),
    };
    (setup, archive)
}

fn good_archive() -> Vec<u8> {
    packed(&[
        (EntryType::Directory, "llama-b10964/", b""),
        PROGRAM,
        LICENCE,
        (
            EntryType::Regular,
            "llama-b10964/libllama.0.4.1.dylib",
            b"lib",
        ),
        (
            EntryType::Symlink,
            "llama-b10964/libllama.dylib",
            b"libllama.0.4.1.dylib",
        ),
    ])
}

fn find_it(setup: &Setup, archive: &ModelFile) -> Result<Place, ModelFileError> {
    find_program(archive, &setup.folders, &GO_ON)
}

#[test]
fn the_program_is_the_one_in_the_adr() {
    let adr = include_str!("../../../../../docs/decisions/0012-download-qwen-in-the-app.md");
    let archive = llama_server();

    assert!(adr.contains(&archive.sha256));
    assert!(adr.contains("11,149,739 bytes"));
    assert_eq!(archive.size, 11_149_739);
    assert!(archive.url.ends_with(&archive.name));
}

#[test]
fn the_archive_is_unpacked_whole_with_its_licence() {
    let (setup, archive) = with_archive(&good_archive());
    assert!(has_program(&archive, &setup.folders));

    let place = find_it(&setup, &archive).unwrap();

    let folder = setup.folders.unpacked();
    assert_eq!(place, Place::Here(folder.join("llama-server")));
    assert_eq!(fs::read(folder.join("llama-server")).unwrap(), SCRIPT);
    assert_eq!(fs::read(folder.join("LICENSE")).unwrap(), b"MIT");
    assert_eq!(fs::read(folder.join("libllama.dylib")).unwrap(), b"lib");
    assert!(!setup.folders.half_unpacked().exists());
}

#[cfg(unix)]
#[test]
fn the_unpacked_program_can_be_started() {
    let (setup, archive) = with_archive(&good_archive());

    let Place::Here(program) = find_it(&setup, &archive).unwrap() else {
        panic!("the program is missing");
    };

    let status = std::process::Command::new(program).status().unwrap();
    assert!(status.success());
}

#[test]
fn it_is_unpacked_once() {
    let (setup, archive) = with_archive(&good_archive());
    let first = find_it(&setup, &archive).unwrap();
    // Not needed any more, so this can only come from the unpacked folder.
    fs::remove_file(setup.folders.downloaded(&archive)).unwrap();

    assert_eq!(find_it(&setup, &archive).unwrap(), first);
    assert!(has_program(&archive, &setup.folders));
}

#[test]
fn without_an_archive_the_program_is_missing() {
    let (setup, archive) = with_archive(&good_archive());
    fs::remove_file(setup.folders.downloaded(&archive)).unwrap();

    let bytes_left = archive.size;
    assert_eq!(
        find_it(&setup, &archive).unwrap(),
        Place::Missing { bytes_left }
    );
    assert!(!has_program(&archive, &setup.folders));
}

#[test]
fn an_interrupted_unpacking_is_never_used_and_starts_again() {
    let (setup, archive) = with_archive(&good_archive());
    let half = setup.folders.half_unpacked().join("llama-b10964");
    fs::create_dir_all(&half).unwrap();
    fs::write(half.join("llama-server"), b"half").unwrap();
    fs::write(half.join("LICENSE"), b"MIT").unwrap();

    find_it(&setup, &archive).unwrap();

    let program = setup.folders.unpacked().join("llama-server");
    assert_eq!(fs::read(program).unwrap(), SCRIPT);
    assert!(!setup.folders.half_unpacked().exists());
}

#[test]
fn an_archive_with_another_checksum_is_not_unpacked_but_deleted() {
    let (setup, archive) = with_archive(&good_archive());
    let path = setup.folders.downloaded(&archive);
    let mut changed = fs::read(&path).unwrap();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&path, changed).unwrap();

    let err = find_it(&setup, &archive).unwrap_err();

    assert!(matches!(err, ModelFileError::Damaged));
    assert!(!path.exists());
    assert!(!setup.folders.unpacked().exists());
}

/// The file opened first is a wrong one. Then the tested one takes its name.
#[test]
fn a_file_swapped_after_it_was_opened_is_not_used() {
    let (setup, archive) = with_archive(&good_archive());
    let path = setup.folders.downloaded(&archive);
    let good = fs::read(&path).unwrap();
    let mut other = good.clone();
    *other.last_mut().unwrap() ^= 1;
    fs::write(&path, &other).unwrap();
    let opened = File::open(&path).unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, &good).unwrap();

    let outcome = program::unpack_open(opened, &archive, &path, &setup.folders);

    assert!(matches!(outcome, Err(ModelFileError::Damaged)));
    assert!(!setup.folders.unpacked().exists());
}

#[test]
fn no_more_than_one_byte_too_many_is_read() {
    let (_setup, archive) = with_archive(b"short");
    let mut endless = io::repeat(b'a').take(1000);

    let content = program::read_tested(&mut endless, &archive).unwrap();

    assert_eq!(content, None);
    assert_eq!(endless.limit(), 1000 - (archive.size + 1));
}

#[cfg(unix)]
#[test]
fn an_archive_of_the_user_that_cannot_be_read_is_missing() {
    let (setup, archive) = with_archive(&good_archive());
    let users = setup.folders.user.join(&archive.name);
    fs::rename(setup.folders.downloaded(&archive), &users).unwrap();
    forbid_reading(&users);

    let place = find_it(&setup, &archive).unwrap();

    assert!(matches!(place, Place::Missing { .. }));
    assert!(!has_program(&archive, &setup.folders));
}

#[test]
fn an_archive_of_the_user_stays() {
    let (setup, archive) = with_archive(&good_archive());
    let users = setup.folders.user.join(&archive.name);
    fs::rename(setup.folders.downloaded(&archive), &users).unwrap();

    find_it(&setup, &archive).unwrap();
    remove(std::slice::from_ref(&archive), &setup.folders).unwrap();

    assert!(users.exists());
    assert!(!setup.folders.unpacked().exists());
}

#[test]
fn an_archive_that_leads_out_of_the_folder_is_refused() {
    let bad: [Entry; 9] = [
        (EntryType::Regular, "llama-b10964/../../outside", b"bad"),
        (EntryType::Regular, "../outside", b"bad"),
        (EntryType::Regular, "/tmp/outside", b"bad"),
        (EntryType::Regular, "outside", b"bad"),
        (EntryType::Symlink, "llama-b10964/link", b"../../outside"),
        (EntryType::Symlink, "llama-b10964/link", b"/tmp/outside"),
        (EntryType::Symlink, "llama-b10964/link", b".."),
        (EntryType::Link, "llama-b10964/link", b"/tmp/outside"),
        (EntryType::Fifo, "llama-b10964/pipe", b""),
    ];
    for entry in bad {
        let (setup, archive) = with_archive(&packed(&[PROGRAM, LICENCE, entry]));

        let err = find_it(&setup, &archive).unwrap_err();

        assert!(matches!(err, ModelFileError::BadArchive), "{entry:?}");
        assert!(!setup.folders.unpacked().exists(), "{entry:?}");
        assert!(!setup.folders.half_unpacked().exists(), "{entry:?}");
        let names = fs::read_dir(&setup.folders.downloads).unwrap().count();
        assert_eq!(names, 1, "only the archive: {entry:?}");
        assert!(!setup._dir.path().join("outside").exists(), "{entry:?}");
    }
}

#[test]
fn an_archive_without_the_program_or_its_licence_is_refused() {
    for entry in [PROGRAM, LICENCE] {
        let (setup, archive) = with_archive(&packed(&[entry]));
        let err = find_it(&setup, &archive).unwrap_err();
        assert!(matches!(err, ModelFileError::BadArchive));
        assert!(!setup.folders.unpacked().exists());
    }
}

#[test]
fn a_broken_archive_says_nothing_about_where_it_is() {
    let whole = good_archive();
    let (setup, archive) = with_archive(&whole[..whole.len() / 2]);

    let err = find_it(&setup, &archive).unwrap_err();

    let home = setup._dir.path().display().to_string();
    assert!(!format!("{err:?} {err}").contains(&home), "{err:?}");
    assert!(!setup.folders.unpacked().exists());
    assert!(!setup.folders.half_unpacked().exists());
}

#[test]
fn remove_deletes_the_program_and_nothing_else() {
    let (setup, archive) = with_archive(&good_archive());
    fs::write(setup.users(), CONTENT).unwrap();
    let unknown = setup.folders.downloads.join("notes.txt");
    fs::write(&unknown, b"not ours").unwrap();
    find_it(&setup, &archive).unwrap();
    fs::create_dir(setup.folders.half_unpacked()).unwrap();

    remove(std::slice::from_ref(&archive), &setup.folders).unwrap();

    assert!(!has_program(&archive, &setup.folders));
    assert!(!setup.folders.unpacked().exists());
    assert!(!setup.folders.half_unpacked().exists());
    assert!(!setup.folders.downloaded(&archive).exists());
    assert!(unknown.exists());
    assert_eq!(fs::read(setup.users()).unwrap(), CONTENT);
}

#[cfg(unix)]
#[test]
fn a_link_in_place_of_the_program_is_not_used_or_followed() {
    use std::os::unix::fs::symlink;
    let (setup, archive) = with_archive(&good_archive());
    fs::write(setup.folders.user.join("llama-server"), b"other").unwrap();
    fs::write(setup.folders.user.join("LICENSE"), b"other").unwrap();
    symlink(&setup.folders.user, setup.folders.unpacked()).unwrap();

    assert!(find_it(&setup, &archive).is_err());
    remove(&[archive], &setup.folders).unwrap();

    let users = setup.folders.user.join("llama-server");
    assert_eq!(fs::read(users).unwrap(), b"other");
}
