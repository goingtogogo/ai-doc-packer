//! `--key-from-stdin`, with a made-up key. Every live run here talks to a server on this
//! machine and names a Keychain service that holds no key.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::Output;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

mod common;
use common::*;

const MADE_UP_KEY: &str = "made-up-key-123";

/// Runs `docpack <args>` live against `base_url`, with `key` on standard input.
fn run_live(setup: &Setup, base_url: &str, args: &[&str], key: &str) -> Output {
    live_command(setup, base_url, args, key).output().unwrap()
}

fn live_command(setup: &Setup, base_url: &str, args: &[&str], key: &str) -> assert_cmd::Command {
    let config = setup.tmp.path().join("local.toml");
    fs::write(&config, format!("base_url = \"{base_url}\"\n")).unwrap();
    let mut command = docpack();
    command
        .env("AIDM_KEYCHAIN_SERVICE", NO_KEY_SERVICE)
        .env_remove("AIDM_SHOW_PROVIDER_ERRORS")
        .args(args)
        .args(["--provider", "live", "--key-from-stdin", "--json", "--db"])
        .arg(&setup.db)
        .arg("--config")
        .arg(&config)
        .write_stdin(key);
    command
}

/// A server on this machine that refuses every request, and quotes the key back as a
/// careless server might. Returns its URL and the headers of each request.
fn echoing_server() -> (String, mpsc::Receiver<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (send, received) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(&stream);
            let headers: Vec<String> = reader
                .by_ref()
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            // Closing with the body unread would break the connection, and lose the echo.
            let length = headers.iter().find_map(|line| {
                let line = line.to_lowercase();
                line.strip_prefix("content-length: ")?.parse::<u64>().ok()
            });
            let _ = std::io::copy(&mut reader.take(length.unwrap_or(0)), &mut std::io::sink());
            let _ = send.send(headers);
            let _ = write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{MADE_UP_KEY}",
                MADE_UP_KEY.len()
            );
        }
    });
    (base_url, received)
}

/// Fails unless the server got the key, and `docpack` showed and saved it nowhere.
fn assert_key_only_reached_the_server(
    setup: &Setup,
    output: &Output,
    received: &mpsc::Receiver<Vec<String>>,
) {
    let headers = received
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("no request came: {}", stderr(output)));
    let wanted = format!("authorization: bearer {MADE_UP_KEY}");
    assert!(headers.iter().any(|line| line.to_lowercase() == wanted));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(MADE_UP_KEY));
    assert!(!stderr(output).contains(MADE_UP_KEY));
    // The index holds the traces.
    let db = fs::read(&setup.db).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains(MADE_UP_KEY));
}

#[test]
fn ask_sends_the_key_from_stdin_to_the_provider_and_nowhere_else() {
    let (base_url, received) = echoing_server();
    let setup = Setup::new(true);
    let packs = repo_packs();
    let args = [
        "ask",
        "Is my passport valid?",
        "--owner",
        "P",
        "--packs-dir",
        packs.to_str().unwrap(),
    ];
    let output = run_live(&setup, &base_url, &args, &format!("{MADE_UP_KEY}\n"));

    assert_key_only_reached_the_server(&setup, &output, &received);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

#[test]
fn pack_sends_the_key_from_stdin_to_the_provider_and_nowhere_else() {
    let (base_url, received) = echoing_server();
    let setup = Setup::new(true);
    let packs = repo_packs();
    let args = [
        "pack",
        "uk-visa",
        "--as-of",
        "2026-12-10",
        "--owner",
        "P",
        "--packs-dir",
        packs.to_str().unwrap(),
    ];
    let output = run_live(&setup, &base_url, &args, MADE_UP_KEY);

    assert_key_only_reached_the_server(&setup, &output, &received);
    // The rules still pick the files, so the run succeeds with a result.
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let out: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["planned_by"], "rules");
    // `http_4xx`: docpack read the reply that quotes the key, not a broken connection.
    let warning = out["warnings"][0]["message"].as_str().unwrap();
    assert!(warning.contains("(http_4xx)"), "{warning}");
}

#[test]
fn classify_sends_the_key_from_stdin_to_the_provider_and_nowhere_else() {
    let (base_url, received) = echoing_server();
    // One file: each refused call may be retried after a wait.
    let one_file = basic_files().into_iter().take(1).collect();
    let setup = Setup::with(one_file, false);
    let output = live_command(&setup, &base_url, &["classify"], MADE_UP_KEY)
        // The owner's debug switch: it prints what the server said.
        .env("AIDM_SHOW_PROVIDER_ERRORS", "1")
        .output()
        .unwrap();

    assert_key_only_reached_the_server(&setup, &output, &received);
    let err = stderr(&output);
    assert!(err.contains("provider error: HTTP 401"), "{err}");
    assert!(err.contains("<key hidden>"), "{err}");
    // The file name still gives a type, so the run succeeds with a result.
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let out: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["files"][0]["model"], "heuristic", "{out}");
}

#[test]
fn a_short_key_from_stdin_is_only_said_to_look_cut_off() {
    let setup = Setup::new(false);
    // No file to classify, so no call is made.
    fs::remove_file(&setup.db).unwrap();
    let empty = setup.tmp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    assert!(
        setup
            .run(&["index", empty.to_str().unwrap()])
            .status
            .success()
    );

    let output = run_live(&setup, "http://127.0.0.1:1", &["classify"], MADE_UP_KEY);
    let err = stderr(&output);
    assert!(
        err.contains("warning: the API key on standard input looks cut off\n"),
        "{err}"
    );
    assert!(!err.contains("add-generic-password"), "{err}");
    assert!(!err.contains("Keychain"), "{err}");
}

#[test]
fn an_empty_stdin_stops_every_command_without_trying_keychain() {
    let setup = Setup::new(true);
    let packs = repo_packs();
    let packs = packs.to_str().unwrap();
    let commands: [&[&str]; 3] = [
        &["classify"],
        &["pack", "uk-visa", "--owner", "P", "--packs-dir", packs],
        &["ask", "Hello?", "--owner", "P", "--packs-dir", packs],
    ];
    for args in commands {
        let output = run_live(&setup, "http://127.0.0.1:1", args, "");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let err = stderr(&output);
        assert!(err.contains("no usable API key on standard input"), "{err}");
        assert!(!err.contains("Keychain"), "{err}");
    }
}

#[test]
fn the_flag_is_bad_usage_without_a_live_provider() {
    let setup = Setup::new(false);
    let runs: [&[&str]; 3] = [
        &["classify", "--replay", "cassettes"],
        &["classify", "--provider", "mock", "--mock-script", "s.json"],
        &["pack", "uk-visa", "--owner", "P", "--no-planner"],
    ];
    for args in runs {
        let output = docpack()
            .args(args)
            .args(["--key-from-stdin", "--db"])
            .arg(&setup.db)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
}
