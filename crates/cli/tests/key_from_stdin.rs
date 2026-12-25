//! `--key-from-stdin`, with a made-up key. Every live run here talks to a server on this
//! machine and names a Keychain service that holds no key.

use std::fs;
use std::io::{BufRead, BufReader, Write};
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
    let config = setup.tmp.path().join("local.toml");
    fs::write(&config, format!("base_url = \"{base_url}\"\n")).unwrap();
    docpack()
        .env("AIDM_KEYCHAIN_SERVICE", NO_KEY_SERVICE)
        .args(args)
        .args(["--provider", "live", "--key-from-stdin", "--json", "--db"])
        .arg(&setup.db)
        .arg("--config")
        .arg(&config)
        .write_stdin(key)
        .output()
        .unwrap()
}

#[test]
fn the_key_from_stdin_goes_to_the_provider_and_nowhere_else() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (send, received) = mpsc::channel();
    // Refuses every request, and quotes the key back as a careless server might.
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let headers: Vec<String> = BufReader::new(&stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            let _ = send.send(headers);
            let _ = write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{MADE_UP_KEY}",
                MADE_UP_KEY.len()
            );
        }
    });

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

    let headers = received
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("no request came: {}", stderr(&output)));
    let wanted = format!("authorization: bearer {MADE_UP_KEY}");
    assert!(headers.iter().any(|line| line.to_lowercase() == wanted));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!stderr(&output).contains(MADE_UP_KEY));
    // The index holds the traces.
    let db = fs::read(&setup.db).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains(MADE_UP_KEY));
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
