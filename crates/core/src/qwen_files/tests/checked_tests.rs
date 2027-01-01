//! The user's own files are read once, and again only after a change.

use std::time::SystemTime;

use super::*;

fn known(setup: &Setup) -> Option<Place> {
    find_known(&model_file(NO_SERVER), &setup.folders).unwrap()
}

fn date(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

/// Other content with the same size and `date`: only reading the file shows the change.
fn swap(path: &Path, content: &[u8], date: SystemTime) {
    fs::write(path, content).unwrap();
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(date).unwrap();
}

#[test]
fn a_good_file_is_read_once() {
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();
    assert_eq!(known(&setup), None);
    assert_eq!(setup.find(), Place::Here(setup.users()));
    swap(&setup.users(), OTHER, date(&setup.users()));

    assert_eq!(known(&setup), Some(Place::Here(setup.users())));
    assert_eq!(setup.find(), Place::Here(setup.users()));
}

#[test]
fn a_wrong_file_is_read_once() {
    let setup = Setup::new();
    fs::write(setup.users(), OTHER).unwrap();
    let missing = Place::Missing { bytes_left: 10 };
    assert_eq!(known(&setup), None);
    assert_eq!(setup.find(), missing);
    swap(&setup.users(), CONTENT, date(&setup.users()));

    assert_eq!(known(&setup), Some(missing.clone()));
    assert_eq!(setup.find(), missing);
}

#[test]
fn a_new_date_or_size_means_reading_again() {
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();
    setup.find();
    let later = date(&setup.users()) + Duration::from_nanos(1000);

    swap(&setup.users(), OTHER, later);
    assert_eq!(known(&setup), None);
    assert_eq!(setup.find(), Place::Missing { bytes_left: 10 });

    swap(&setup.users(), b"short", later);
    assert_eq!(known(&setup), Some(Place::Missing { bytes_left: 10 }));
}

#[test]
fn both_files_are_remembered() {
    let setup = Setup::new();
    let other = ModelFile {
        name: "vision.gguf".to_string(),
        ..model_file(NO_SERVER)
    };
    for file in [&model_file(NO_SERVER), &other] {
        fs::write(setup.folders.user.join(&file.name), CONTENT).unwrap();
        find(file, &setup.folders, &GO_ON).unwrap();
    }

    assert!(matches!(known(&setup), Some(Place::Here(_))));
    let vision = find_known(&other, &setup.folders).unwrap();
    assert!(matches!(vision, Some(Place::Here(_))));
}

#[test]
fn a_stopped_check_is_not_remembered() {
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();
    let stop = AtomicBool::new(true);

    let outcome = find(&model_file(NO_SERVER), &setup.folders, &stop);

    assert!(matches!(outcome, Err(ModelFileError::Stopped)));
    assert_eq!(known(&setup), None);
}

#[test]
fn a_broken_list_only_means_reading_again() {
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();
    fs::write(setup.folders.downloads.join("checked.json"), b"{half").unwrap();

    assert_eq!(known(&setup), None);
    setup.find();
    assert_eq!(known(&setup), Some(Place::Here(setup.users())));
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_is_not_missing() {
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();
    // Also if it was checked before: taking the permission away does not change its date.
    setup.find();
    forbid_reading(&setup.users());
    let file = model_file(NO_SERVER);

    let known = find_known(&file, &setup.folders);
    let found = find(&file, &setup.folders, &GO_ON);

    assert!(matches!(known, Err(ModelFileError::Unreadable)));
    assert!(matches!(found, Err(ModelFileError::Unreadable)));
    // The app's own download is enough, whatever the user's file is.
    fs::write(setup.downloaded(), CONTENT).unwrap();
    assert_eq!(setup.find(), Place::Here(setup.downloaded()));
}

#[cfg(unix)]
#[test]
fn nothing_is_written_into_the_users_folder() {
    use std::os::unix::fs::symlink;
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();
    fs::remove_dir(&setup.folders.downloads).unwrap();
    symlink(&setup.folders.user, &setup.folders.downloads).unwrap();

    assert_eq!(setup.find(), Place::Here(setup.users()));

    assert_eq!(fs::read_dir(&setup.folders.user).unwrap().count(), 1);
}
