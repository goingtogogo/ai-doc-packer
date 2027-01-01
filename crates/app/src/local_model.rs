//! Qwen on this Mac: the app starts llama.cpp's `llama-server` when a run first needs it, and
//! stops it when the user goes back to Nebius or the app ends.

use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use doc_packer_core::provider::{ApiKey, Provider};

/// Overrides the folder with Qwen's two files.
const MODEL_DIR_ENV: &str = "AIDM_LOCAL_MODEL_DIR";
const MODEL_FILE: &str = "Qwen3.5-4B-Q4_K_M.gguf";
/// The part that reads pictures.
const VISION_FILE: &str = "mmproj-Qwen3.5-4B-BF16.gguf";

/// Where Homebrew puts it. An app opened from Finder does not get the Terminal's `PATH`.
const PROGRAMS: [&str; 2] = [
    "/opt/homebrew/bin/llama-server",
    "/usr/local/bin/llama-server",
];

/// Loading takes about 10 seconds on an M1 with 8 GB.
const START_LIMIT: Duration = Duration::from_secs(120);
const START_POLL: Duration = Duration::from_millis(200);

/// Runs `"$@"` until this script's input closes. macOS closes it however the app ends, even in
/// a crash, so Qwen never stays behind in memory. The input's first line is the key.
const RUN_UNTIL_INPUT_CLOSES: &str = r#"
exec 3<&0
read -r key <&3
printf '%s\n' "$key" | "$@" 3<&- &
server=$!
(read -r _ <&3; kill -9 "$server") &
watcher=$!
wait "$server"
kill "$watcher"
"#;

/// The one Qwen of this app session, shared by the chat and labelling.
#[derive(Clone, Default)]
pub struct LocalModel {
    server: Arc<Mutex<Option<Server>>>,
}

impl LocalModel {
    /// Qwen, started first if it is not running. Blocks while it loads, so call it on a
    /// background thread. `stop` is the run's Stop button.
    pub fn provider(&self, stop: &AtomicBool) -> anyhow::Result<Provider> {
        let mut slot = self.server.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(server) = slot.as_ref()
            && server.is_running()
        {
            return Ok(server.provider());
        }
        // The old one goes first: two would not fit in 8 GB of memory.
        *slot = None;
        let server = Server::start(&ModelFiles::find()?, stop)?;
        Ok(slot.insert(server).provider())
    }

    /// Frees the memory. The next run that needs Qwen starts it again.
    pub fn stop(&self) {
        *self.server.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// What is missing on this Mac for Qwen, in words for Settings; `None` if nothing is.
pub fn what_is_missing() -> Option<String> {
    ModelFiles::find().err().map(|err| err.to_string())
}

struct ModelFiles {
    program: PathBuf,
    model: PathBuf,
    vision: PathBuf,
}

impl ModelFiles {
    fn find() -> anyhow::Result<ModelFiles> {
        ModelFiles::find_in(PROGRAMS.map(PathBuf::from).as_slice(), &model_dir()?)
    }

    fn find_in(programs: &[PathBuf], dir: &Path) -> anyhow::Result<ModelFiles> {
        let Some(program) = programs.iter().find(|path| path.is_file()) else {
            bail!(
                "The AI on this Mac needs the program llama.cpp. To install it, run this in Terminal: brew install llama.cpp"
            );
        };
        let files = ModelFiles {
            program: program.clone(),
            model: dir.join(MODEL_FILE),
            vision: dir.join(VISION_FILE),
        };
        if !files.model.is_file() || !files.vision.is_file() {
            bail!(
                "The AI's files are not on this Mac yet. Put {MODEL_FILE} and {VISION_FILE} in {}",
                dir.display()
            );
        }
        Ok(files)
    }
}

#[cfg(not(test))]
fn model_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(MODEL_DIR_ENV) {
        return Ok(PathBuf::from(dir));
    }
    let home = dirs::home_dir().context("cannot find your home folder")?;
    Ok(home.join("models/Qwen3.5-4B-GGUF"))
}

/// No test may start the real Qwen: it would take the computer's memory.
#[cfg(test)]
fn model_dir() -> anyhow::Result<PathBuf> {
    Ok(PathBuf::from("/no-such-folder").join(MODEL_DIR_ENV))
}

struct Server {
    process: Arc<Mutex<Child>>,
    base_url: String,
    key: ApiKey,
}

impl Server {
    fn start(files: &ModelFiles, stop: &AtomicBool) -> anyhow::Result<Server> {
        // A free port, not a fixed one: another program could be listening there and would
        // get the documents.
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .context("The AI on this Mac can't start: no free port")?
            .port();
        // New each time, so no other program or web page on this Mac can use this server.
        let key = ApiKey::new(uuid::Uuid::new_v4().simple().to_string())?;
        let process = run_until_dropped(&files.program, &arguments(files, port), &key)
            .context("The AI on this Mac can't start")?;
        let server = Server {
            process: Arc::new(Mutex::new(process)),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            key,
        };
        server.wait_until_ready(port, stop)?;
        Ok(server)
    }

    fn wait_until_ready(&self, port: u16, stop: &AtomicBool) -> anyhow::Result<()> {
        let health = format!("http://127.0.0.1:{port}/health");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(2)))
            .proxy(None)
            .build()
            .into();
        let started = Instant::now();
        while started.elapsed() < START_LIMIT {
            if stop.load(Ordering::Relaxed) {
                bail!("Stopped while the AI was starting");
            }
            if !self.is_running() {
                bail!(
                    "The AI on this Mac stopped while it was starting. Close some apps and try again"
                );
            }
            // It answers with an error until the model is loaded.
            if agent.get(&health).call().is_ok() {
                return Ok(());
            }
            std::thread::sleep(START_POLL);
        }
        bail!("The AI on this Mac took too long to start. Close some apps and try again")
    }

    fn is_running(&self) -> bool {
        is_running(&self.process)
    }

    /// Its calls end as cancelled once Qwen is gone, so no file gets a guess for a label.
    fn provider(&self) -> Provider {
        let process = self.process.clone();
        Provider::live(&self.base_url, &self.key)
            .with_stop_check(Arc::new(move || !is_running(&process)))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        end(&mut self.process.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

fn is_running(process: &Mutex<Child>) -> bool {
    let mut process = process.lock().unwrap_or_else(PoisonError::into_inner);
    matches!(process.try_wait(), Ok(None))
}

/// Closes the script's input, which stops the program, and waits until it is gone.
fn end(process: &mut Child) {
    drop(process.stdin.take());
    // Fails only if it was waited for already.
    let _ = process.wait();
}

/// Its output is thrown away: it could hold document text.
fn run_until_dropped(program: &Path, arguments: &[String], key: &ApiKey) -> std::io::Result<Child> {
    let mut process = Command::new("/bin/sh")
        .args(["-c", RUN_UNTIL_INPUT_CLOSES, "sh"])
        .arg(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Not an argument or environment variable: other programs on this Mac can read those.
    if let Some(input) = process.stdin.as_mut() {
        writeln!(input, "{}", key.secret())?;
    }
    Ok(process)
}

/// The settings Qwen was tested with on an M1 with 8 GB.
fn arguments(files: &ModelFiles, port: u16) -> Vec<String> {
    let port = port.to_string();
    let model = files.model.to_string_lossy();
    let vision = files.vision.to_string_lossy();
    [
        ["--model", &model],
        ["--mmproj", &vision],
        ["--host", "127.0.0.1"],
        ["--port", &port],
        ["--n-gpu-layers", "99"],
        ["--parallel", "1"],
        ["--ctx-size", "16384"],
        ["--cache-ram", "512"],
        ["--ctx-checkpoints", "8"],
        ["--checkpoint-min-step", "256"],
        ["--image-max-tokens", "1200"],
        ["--api-key-file", "/dev/stdin"],
    ]
    .iter()
    .flatten()
    .map(|argument| argument.to_string())
    .chain(["--offline".to_string()])
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::provider::{ChatRequest, Message, ProviderError};
    use std::fs;
    use std::ops::ControlFlow;
    use tempfile::TempDir;

    fn files(program: &str) -> ModelFiles {
        ModelFiles {
            program: PathBuf::from(program),
            model: PathBuf::from("model.gguf"),
            vision: PathBuf::from("vision.gguf"),
        }
    }

    fn key() -> ApiKey {
        ApiKey::new("made-up").unwrap()
    }

    fn is_alive(pid: &str) -> bool {
        let found = Command::new("/bin/ps").args(["-p", pid]).output().unwrap();
        found.status.success()
    }

    /// The program the script runs, once it runs.
    fn program_pid(script: &Child) -> String {
        for _ in 0..100 {
            let found = Command::new("/usr/bin/pgrep")
                .args(["-x", "-P", &script.id().to_string(), "sleep"])
                .output()
                .unwrap();
            let pid = String::from_utf8(found.stdout).unwrap().trim().to_string();
            if !pid.is_empty() {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the program did not start");
    }

    #[test]
    fn the_program_ends_when_its_input_closes() {
        let program = Path::new("/bin/sleep");
        let mut script = run_until_dropped(program, &["1000".to_string()], &key()).unwrap();
        let pid = program_pid(&script);
        assert!(is_alive(&pid));

        // What macOS does when the app ends, however it ends.
        end(&mut script);

        assert!(!is_alive(&pid));
    }

    #[test]
    fn a_program_that_stops_by_itself_is_an_error() {
        let stop = AtomicBool::new(false);
        let err = Server::start(&files("/usr/bin/false"), &stop)
            .err()
            .unwrap();
        assert!(err.to_string().contains("stopped while it was starting"));
    }

    #[test]
    fn the_stop_button_ends_the_wait() {
        let stop = AtomicBool::new(true);
        // Runs for ever with any arguments, and never answers.
        let err = Server::start(&files("/usr/bin/yes"), &stop).err().unwrap();
        assert!(err.to_string().contains("Stopped"));
    }

    #[test]
    fn a_missing_program_or_file_says_what_to_do() {
        let dir = TempDir::new().unwrap();
        let program = dir.path().join("llama-server");
        let find = || ModelFiles::find_in(std::slice::from_ref(&program), dir.path());

        let message = find().err().unwrap().to_string();
        assert!(message.contains("brew install llama.cpp"), "{message}");

        fs::write(&program, "").unwrap();
        fs::write(dir.path().join(MODEL_FILE), "").unwrap();
        let message = find().err().unwrap().to_string();
        assert!(message.contains(VISION_FILE), "{message}");

        fs::write(dir.path().join(VISION_FILE), "").unwrap();
        assert!(find().is_ok());
    }

    /// What another program of this user can read about a running one.
    #[test]
    fn other_programs_cannot_read_the_key() {
        let program = Path::new("/bin/sleep");
        let mut script = run_until_dropped(program, &["1000".to_string()], &key()).unwrap();
        let pids = format!("{},{}", script.id(), program_pid(&script));
        let seen = Command::new("/bin/ps")
            .args(["-Eww", "-o", "command=", "-p", &pids])
            .output()
            .unwrap();
        end(&mut script);

        let seen = String::from_utf8_lossy(&seen.stdout);
        assert!(seen.contains("sleep 1000"), "{seen}");
        assert!(!seen.contains(key().secret()), "{seen}");
    }

    #[test]
    fn the_program_gets_the_key_on_its_input() {
        let dir = TempDir::new().unwrap();
        let copy = dir.path().join("copy");
        let arguments = [copy.display().to_string()];
        let mut script = run_until_dropped(Path::new("/usr/bin/tee"), &arguments, &key()).unwrap();
        // Not `wait`: it closes the input first, which kills the program.
        while script.try_wait().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let got = fs::read_to_string(copy).unwrap();
        assert_eq!(got.trim(), key().secret());
    }

    #[test]
    fn calls_end_as_cancelled_once_the_program_is_gone() {
        let process = run_until_dropped(Path::new("/usr/bin/false"), &[], &key()).unwrap();
        let server = Server {
            process: Arc::new(Mutex::new(process)),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            key: key(),
        };
        while server.is_running() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let request = ChatRequest::new("m", vec![Message::user("hello")]);
        let answer = server
            .provider()
            .chat(&request, &mut |_| ControlFlow::Continue(()));
        assert!(
            matches!(answer, Err(ProviderError::Cancelled { .. })),
            "{answer:?}"
        );
    }

    #[test]
    fn only_this_mac_can_connect() {
        let arguments = arguments(&files("llama-server"), 1234);
        let host = arguments.iter().position(|a| a == "--host").unwrap();
        assert_eq!(arguments[host + 1], "127.0.0.1");
    }
}
