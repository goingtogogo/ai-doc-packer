use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Instant;

use tempfile::TempDir;

use super::*;

mod checked_tests;
mod program_tests;

const CONTENT: &[u8] = b"0123456789";
const CONTENT_SHA256: &str = "84d89877f0d4041efb6bf91a16f0248f2fd573e6af05c19f96bedb9f882f7882";
/// Of `a`, one time more than the read buffer holds.
const LONG_SHA256: &str = "4a3f0c0c213adea174f9a3d4c13177315b588bdb2e9c1012d3d0bf0453ca0f6a";
/// The right size, but another file.
const OTHER: &[u8] = b"abcdefghij";
/// Nothing listens there, so a test that needs no request fails if one is made.
const NO_SERVER: &str = "http://127.0.0.1:1/model.gguf";

static GO_ON: AtomicBool = AtomicBool::new(false);

/// Both folders in a temporary place, never the real ones.
struct Setup {
    _dir: TempDir,
    folders: ModelFolders,
}

impl Setup {
    fn new() -> Setup {
        let dir = TempDir::new().unwrap();
        let folders = ModelFolders::new(&dir.path().join("app"), &dir.path().join("home"));
        fs::create_dir_all(&folders.downloads).unwrap();
        fs::create_dir_all(&folders.user).unwrap();
        Setup { _dir: dir, folders }
    }

    fn with_part(content: &[u8]) -> Setup {
        let setup = Setup::new();
        fs::write(setup.part(), content).unwrap();
        setup
    }

    fn part(&self) -> PathBuf {
        self.folders.downloads.join("model.gguf.part")
    }

    fn downloaded(&self) -> PathBuf {
        self.folders.downloads.join("model.gguf")
    }

    fn users(&self) -> PathBuf {
        self.folders.user.join("model.gguf")
    }

    fn download(&self, url: &str) -> Result<PathBuf, ModelFileError> {
        download(&model_file(url), &self.folders, &GO_ON, &mut |_| {})
    }

    fn find(&self) -> Place {
        find(&model_file(NO_SERVER), &self.folders, &GO_ON).unwrap()
    }

    fn assert_downloaded(&self) {
        assert_eq!(fs::read(self.downloaded()).unwrap(), CONTENT);
        assert!(!self.part().exists());
    }

    fn assert_nothing_kept(&self) {
        assert!(!self.downloaded().exists());
        assert!(!self.part().exists());
    }
}

fn model_file(url: &str) -> ModelFile {
    ModelFile {
        name: "model.gguf".to_string(),
        url: url.to_string(),
        size: CONTENT.len() as u64,
        sha256: CONTENT_SHA256.to_string(),
    }
}

#[cfg(unix)]
fn forbid_reading(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
}

fn reply(head: &str, body: &[u8]) -> Vec<u8> {
    let mut reply = format!("HTTP/1.1 {head}\r\nconnection: close\r\n\r\n").into_bytes();
    reply.extend_from_slice(body);
    reply
}

/// Gives one of `replies` to each connection, then closes. The receiver gets each request.
fn serve(replies: Vec<Vec<u8>>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/model.gguf", listener.local_addr().unwrap());
    let (requests, seen) = mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            requests.send(read_request(&mut socket)).unwrap();
            // The client may hang up first, for example when it gets too much.
            let _ = socket.write_all(&reply);
        }
    });
    (url, seen)
}

fn read_request(socket: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        socket.read_exact(&mut byte).unwrap();
        request.push(byte[0]);
    }
    String::from_utf8(request).unwrap().to_lowercase()
}

#[test]
fn the_list_is_the_one_in_the_adr() {
    let files = qwen_files();
    let adr = include_str!("../../../../docs/decisions/0012-download-qwen-in-the-app.md");

    assert_eq!(files.len(), 2);
    for file in &files {
        assert!(adr.contains(&format!("`{}`", file.name)));
        assert!(adr.contains(&file.sha256));
        assert!(file.url.ends_with(&file.name));
    }
    assert_eq!(files[0].size, 2_707_513_696);
    assert_eq!(files[1].size, 675_568_768);
}

#[test]
fn a_new_file_is_downloaded_with_progress() {
    let setup = Setup::new();
    let (url, requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", CONTENT)]);
    let mut progress = Vec::new();

    let path = download(&model_file(&url), &setup.folders, &GO_ON, &mut |bytes| {
        progress.push(bytes)
    })
    .unwrap();

    assert_eq!(path, setup.downloaded());
    setup.assert_downloaded();
    assert_eq!(progress.first(), Some(&0));
    assert_eq!(progress.last(), Some(&10));
    assert!(!requests.recv().unwrap().contains("range:"));
}

#[test]
fn the_download_folder_is_made_when_needed() {
    let setup = Setup::new();
    fs::remove_dir_all(setup.folders.downloads.parent().unwrap()).unwrap();
    let (url, _requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", CONTENT)]);

    setup.download(&url).unwrap();

    setup.assert_downloaded();
}

#[test]
fn a_half_file_is_continued_also_after_a_redirect() {
    let setup = Setup::with_part(b"0123");
    let (url, requests) = serve(vec![
        reply(
            "302 Found\r\nlocation: /elsewhere\r\ncontent-length: 0",
            b"",
        ),
        reply(
            "206 Partial Content\r\ncontent-range: bytes 4-9/10\r\ncontent-length: 6",
            b"456789",
        ),
    ]);
    let mut progress = Vec::new();

    download(&model_file(&url), &setup.folders, &GO_ON, &mut |bytes| {
        progress.push(bytes)
    })
    .unwrap();

    setup.assert_downloaded();
    assert_eq!(progress.first(), Some(&4));
    requests.recv().unwrap();
    let second = requests.recv().unwrap();
    assert!(second.contains("get /elsewhere") && second.contains("range: bytes=4-"));
}

#[test]
fn a_server_that_sends_the_whole_file_again_starts_from_zero() {
    let setup = Setup::with_part(b"0123");
    let (url, _requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", CONTENT)]);

    setup.download(&url).unwrap();

    setup.assert_downloaded();
}

#[test]
fn an_error_page_does_not_cost_the_half_file() {
    for head in ["200 OK\r\ncontent-length: 5", "200 OK"] {
        let setup = Setup::with_part(b"0123");
        let (url, _requests) = serve(vec![reply(head, b"later")]);

        let err = setup.download(&url).unwrap_err();

        assert!(matches!(err, ModelFileError::Refused { status: 200 }));
        assert_eq!(fs::read(setup.part()).unwrap(), b"0123", "{head}");
    }
}

#[test]
fn a_rest_from_the_wrong_place_is_damaged() {
    for head in [
        "206 Partial Content\r\ncontent-range: bytes 0-9/10\r\ncontent-length: 10",
        "206 Partial Content\r\ncontent-length: 10",
        "416 Range Not Satisfiable\r\ncontent-length: 10",
    ] {
        let setup = Setup::with_part(b"0123");
        let (url, _requests) = serve(vec![reply(head, CONTENT)]);

        let err = setup.download(&url).unwrap_err();

        assert!(matches!(err, ModelFileError::Damaged), "{head}: {err:?}");
        setup.assert_nothing_kept();
    }
}

#[test]
fn a_server_that_refuses_keeps_the_half_file() {
    let setup = Setup::with_part(b"0123");
    let (url, _requests) = serve(vec![reply("404 Not Found\r\ncontent-length: 0", b"")]);

    let err = setup.download(&url).unwrap_err();

    assert!(matches!(err, ModelFileError::Refused { status: 404 }));
    assert_eq!(fs::read(setup.part()).unwrap(), b"0123");
}

#[test]
fn more_bytes_than_expected_are_damaged() {
    let setup = Setup::with_part(b"0123");
    // No length in the reply, so only counting shows it.
    let head = "206 Partial Content\r\ncontent-range: bytes 4-9/10";
    let (url, _requests) = serve(vec![reply(head, b"456789 and more")]);

    let err = setup.download(&url).unwrap_err();

    assert!(matches!(err, ModelFileError::Damaged));
    setup.assert_nothing_kept();
}

#[test]
fn a_wrong_file_of_the_right_size_is_deleted() {
    let setup = Setup::new();
    let (url, _requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", OTHER)]);

    let err = setup.download(&url).unwrap_err();

    assert!(matches!(err, ModelFileError::Damaged));
    setup.assert_nothing_kept();
}

#[test]
fn a_lost_connection_keeps_what_came() {
    // With and without a length: the second only looks like a normal end.
    for length in ["\r\ncontent-length: 8", ""] {
        let setup = Setup::with_part(b"01");
        let head = format!("206 Partial Content\r\ncontent-range: bytes 2-9/10{length}");
        let (url, _requests) = serve(vec![reply(&head, b"23")]);

        let err = setup.download(&url).unwrap_err();

        assert!(matches!(err, ModelFileError::NoConnection), "{head}");
        assert_eq!(fs::read(setup.part()).unwrap(), b"0123");
        assert_eq!(setup.find(), Place::Missing { bytes_left: 6 });
    }
}

#[test]
fn silence_in_the_middle_of_a_file_is_a_lost_connection() {
    let setup = Setup::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/model.gguf", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        read_request(&mut socket);
        let half = reply("200 OK\r\ncontent-length: 10", b"0123");
        socket.write_all(&half).unwrap();
        // Keeps the connection open until the client gives up.
        let _ = socket.read(&mut [0]);
    });

    let err = download_within(
        Duration::from_millis(300),
        &model_file(&url),
        &setup.folders,
        &GO_ON,
        &mut |_| {},
    )
    .unwrap_err();

    assert!(matches!(err, ModelFileError::NoConnection));
    assert_eq!(fs::read(setup.part()).unwrap(), b"0123");
}

#[test]
fn no_server_is_no_connection() {
    let err = Setup::new().download(NO_SERVER).unwrap_err();
    assert!(matches!(err, ModelFileError::NoConnection));
}

#[test]
fn a_silent_server_is_a_lost_connection() {
    let setup = Setup::new();
    // macOS accepts the connection, but nobody ever answers.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/model.gguf", silent.local_addr().unwrap());

    let err = download_within(
        Duration::from_millis(300),
        &model_file(&url),
        &setup.folders,
        &GO_ON,
        &mut |_| {},
    )
    .unwrap_err();

    assert!(matches!(err, ModelFileError::NoConnection));
}

#[test]
fn stop_works_while_the_server_is_silent() {
    let setup = Setup::new();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/model.gguf", silent.local_addr().unwrap());
    let stop = AtomicBool::new(false);
    let started = Instant::now();

    let err = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
        });
        download(&model_file(&url), &setup.folders, &stop, &mut |_| {}).unwrap_err()
    });

    assert!(matches!(err, ModelFileError::Stopped));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_download_stopped_in_the_middle_continues_there() {
    let setup = Setup::new();
    let (url, requests) = serve(vec![
        reply("200 OK\r\ncontent-length: 10", b"0123"),
        reply(
            "206 Partial Content\r\ncontent-range: bytes 4-9/10\r\ncontent-length: 6",
            b"456789",
        ),
    ]);
    let stop = AtomicBool::new(false);

    let err = download(&model_file(&url), &setup.folders, &stop, &mut |bytes| {
        stop.store(bytes == 4, Ordering::Relaxed);
    })
    .unwrap_err();

    assert!(matches!(err, ModelFileError::Stopped));
    assert_eq!(fs::read(setup.part()).unwrap(), b"0123");
    assert_eq!(setup.find(), Place::Missing { bytes_left: 6 });

    setup.download(&url).unwrap();

    setup.assert_downloaded();
    requests.recv().unwrap();
    assert!(requests.recv().unwrap().contains("range: bytes=4-"));
}

#[test]
fn a_stop_after_the_last_byte_leaves_only_the_check() {
    let setup = Setup::new();
    let (url, _requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", CONTENT)]);
    let stop = AtomicBool::new(false);

    let err = download(&model_file(&url), &setup.folders, &stop, &mut |bytes| {
        stop.store(bytes == 10, Ordering::Relaxed);
    })
    .unwrap_err();

    assert!(matches!(err, ModelFileError::Stopped));
    assert!(!setup.downloaded().exists());
    assert_eq!(setup.find(), Place::Missing { bytes_left: 0 });
    setup.download(NO_SERVER).unwrap();
    setup.assert_downloaded();
}

#[test]
fn a_stop_during_the_check_keeps_the_half_file() {
    let setup = Setup::with_part(CONTENT);
    let stop = AtomicBool::new(true);

    let err = download(&model_file(NO_SERVER), &setup.folders, &stop, &mut |_| {}).unwrap_err();

    assert!(matches!(err, ModelFileError::Stopped));
    assert_eq!(fs::read(setup.part()).unwrap(), CONTENT);
}

#[test]
fn a_complete_half_file_with_other_content_is_deleted() {
    let setup = Setup::with_part(OTHER);

    let err = setup.download(NO_SERVER).unwrap_err();

    assert!(matches!(err, ModelFileError::Damaged));
    setup.assert_nothing_kept();
}

#[test]
fn a_half_file_that_is_too_long_starts_from_zero() {
    let setup = Setup::with_part(b"0123456789 and more");
    let (url, requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", CONTENT)]);
    assert_eq!(setup.find(), Place::Missing { bytes_left: 10 });

    setup.download(&url).unwrap();

    setup.assert_downloaded();
    assert!(!requests.recv().unwrap().contains("range:"));
}

#[test]
fn a_downloaded_file_is_not_downloaded_again() {
    let setup = Setup::new();
    fs::write(setup.downloaded(), CONTENT).unwrap();

    assert_eq!(setup.find(), Place::Here(setup.downloaded()));
    assert_eq!(setup.download(NO_SERVER).unwrap(), setup.downloaded());
}

#[test]
fn two_downloads_of_one_file_do_not_mix() {
    let setup = Setup::with_part(b"0123");
    let other = open_part(&setup.part()).unwrap();
    other.lock().unwrap();

    let err = setup.download(NO_SERVER).unwrap_err();

    assert!(matches!(err, ModelFileError::AlreadyRunning));
    assert_eq!(fs::read(setup.part()).unwrap(), b"0123");
}

#[test]
fn the_users_file_is_used_where_it_is() {
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();

    assert_eq!(setup.find(), Place::Here(setup.users()));
}

#[test]
fn another_file_of_the_user_is_left_alone() {
    for content in [OTHER, b"short"] {
        let setup = Setup::new();
        fs::write(setup.users(), content).unwrap();
        let (url, _requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", CONTENT)]);
        assert_eq!(setup.find(), Place::Missing { bytes_left: 10 });

        setup.download(&url).unwrap();

        assert_eq!(setup.find(), Place::Here(setup.downloaded()));
        assert_eq!(fs::read(setup.users()).unwrap(), content);
    }
}

#[test]
fn a_stop_while_checking_the_users_file_is_not_missing() {
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();

    let outcome = find(
        &model_file(NO_SERVER),
        &setup.folders,
        &AtomicBool::new(true),
    );

    assert!(matches!(outcome, Err(ModelFileError::Stopped)));
}

#[test]
fn a_file_longer_than_the_read_buffer_is_checked_whole() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("long");
    fs::write(&path, vec![b'a'; READ_BUFFER_BYTES + 1]).unwrap();

    assert_eq!(sha256_of(&path, &GO_ON).unwrap(), LONG_SHA256);
}

#[test]
fn only_missing_files_count_as_left() {
    let places = [
        Place::Here(PathBuf::from("a")),
        Place::Missing { bytes_left: 6 },
        Place::Missing { bytes_left: 10 },
    ];
    assert_eq!(bytes_left(&places), 16);
}

#[test]
fn remove_deletes_only_what_was_downloaded() {
    let setup = Setup::with_part(b"0123");
    fs::write(setup.downloaded(), CONTENT).unwrap();
    fs::write(setup.users(), CONTENT).unwrap();
    let unknown = setup.folders.downloads.join("notes.txt");
    fs::write(&unknown, b"not ours").unwrap();
    let files = [model_file(NO_SERVER)];

    remove(&files, &setup.folders).unwrap();

    setup.assert_nothing_kept();
    assert!(unknown.exists());
    assert_eq!(fs::read(setup.users()).unwrap(), CONTENT);
    // Nothing is left to delete, and that is fine.
    remove(&files, &setup.folders).unwrap();
}

#[cfg(unix)]
#[test]
fn links_to_the_users_files_are_not_followed() {
    use std::os::unix::fs::symlink;
    let setup = Setup::new();
    fs::write(setup.users(), b"0123").unwrap();
    symlink(setup.users(), setup.downloaded()).unwrap();
    symlink(setup.users(), setup.part()).unwrap();
    // A server that would answer, so only the link can be what stops it.
    let (url, _requests) = serve(vec![reply("200 OK\r\ncontent-length: 10", CONTENT)]);

    assert!(matches!(setup.download(&url), Err(ModelFileError::Io(_))));
    remove(&[model_file(NO_SERVER)], &setup.folders).unwrap();

    assert_eq!(fs::read(setup.users()).unwrap(), b"0123");
}

#[cfg(unix)]
#[test]
fn a_download_folder_that_is_a_link_is_refused() {
    use std::os::unix::fs::symlink;
    let setup = Setup::new();
    fs::write(setup.users(), CONTENT).unwrap();
    fs::remove_dir(&setup.folders.downloads).unwrap();
    symlink(&setup.folders.user, &setup.folders.downloads).unwrap();

    let downloaded = setup.download(NO_SERVER);
    let removed = remove(&[model_file(NO_SERVER)], &setup.folders);

    assert!(matches!(downloaded, Err(ModelFileError::NotOwnFolder)));
    assert!(matches!(removed, Err(ModelFileError::NotOwnFolder)));
    assert_eq!(fs::read(setup.users()).unwrap(), CONTENT);
    assert_eq!(setup.find(), Place::Here(setup.users()));
}

#[cfg(unix)]
#[test]
fn a_users_folder_that_links_to_the_downloads_is_left_alone() {
    use std::os::unix::fs::symlink;
    for (content, is_good) in [(CONTENT, true), (OTHER, false), (b"short", false)] {
        let setup = Setup::new();
        fs::remove_dir(&setup.folders.user).unwrap();
        symlink(&setup.folders.downloads, &setup.folders.user).unwrap();
        fs::write(setup.users(), content).unwrap();

        let downloaded = setup.download(NO_SERVER);
        let removed = remove(&[model_file(NO_SERVER)], &setup.folders);

        assert!(matches!(downloaded, Err(ModelFileError::NotOwnFolder)));
        assert!(matches!(removed, Err(ModelFileError::NotOwnFolder)));
        assert_eq!(fs::read(setup.users()).unwrap(), content);
        // The right size is not enough here.
        let here = Place::Here(setup.users());
        assert_eq!(setup.find() == here, is_good);
    }
}

#[cfg(unix)]
#[test]
fn an_app_folder_that_links_into_the_users_folder_is_refused() {
    use std::os::unix::fs::symlink;
    let setup = Setup::new();
    let app_dir = setup.folders.downloads.parent().unwrap();
    fs::remove_dir_all(app_dir).unwrap();
    symlink(&setup.folders.user, app_dir).unwrap();

    let first = setup.download(NO_SERVER);
    assert!(matches!(first, Err(ModelFileError::NotOwnFolder)));
    assert!(!setup.folders.downloads.exists());

    fs::create_dir(&setup.folders.downloads).unwrap();
    fs::write(setup.downloaded(), OTHER).unwrap();
    let downloaded = setup.download(NO_SERVER);
    let removed = remove(&[model_file(NO_SERVER)], &setup.folders);

    assert!(matches!(downloaded, Err(ModelFileError::NotOwnFolder)));
    assert!(matches!(removed, Err(ModelFileError::NotOwnFolder)));
    assert_eq!(fs::read(setup.downloaded()).unwrap(), OTHER);
    assert_eq!(setup.find(), Place::Missing { bytes_left: 10 });
}

#[test]
fn a_full_disk_has_its_own_error() {
    let full = io::Error::from(io::ErrorKind::StorageFull);
    assert!(matches!(full.into(), ModelFileError::DiskFull));
}

#[test]
fn the_download_needs_one_gigabyte_more_than_it_takes() {
    assert!(disk::compare(10, 1_000_000_010).is_ok());
    let err = disk::compare(10, 1_000_000_009).unwrap_err();
    assert!(matches!(
        err,
        ModelFileError::TooLittleSpace {
            needed: 1_000_000_010,
            free: 1_000_000_009
        }
    ));
}

#[test]
fn space_is_checked_before_the_folder_exists() {
    let dir = TempDir::new().unwrap();
    let folders = ModelFolders::new(&dir.path().join("app"), &dir.path().join("home"));

    let err = check_space(&folders, 1 << 60).unwrap_err();

    assert!(matches!(err, ModelFileError::TooLittleSpace { free, .. } if free > 0));
    assert!(!folders.downloads.exists());
}

#[cfg(unix)]
#[test]
fn a_disk_without_apples_number_still_has_one() {
    assert!(disk::empty_bytes(TempDir::new().unwrap().path()).unwrap() > 0);
}
