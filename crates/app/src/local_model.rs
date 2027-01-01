//! Qwen on this Mac: the app starts llama.cpp's `llama-server` when a run first needs it, and
//! stops it when the user goes back to Nebius or the app ends.

use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use doc_packer_core::provider::{ApiKey, Provider};
use doc_packer_core::qwen_files::{
    self, ModelFile, ModelFileError, ModelFolders, Place, find_known, find_program, has_program,
};

/// Overrides the folder where the user put Qwen's two files.
#[cfg(not(test))]
const MODEL_DIR_ENV: &str = "AIDM_LOCAL_MODEL_DIR";

const NO_PROGRAM: &str = "The AI on this Mac needs the program llama.cpp. To install it, run this in Terminal: brew install llama.cpp";

/// Always this commit, as in the README: the app uses no other version.
const MODEL_PAGE: &str = "https://huggingface.co/lmstudio-community/Qwen3.5-4B-GGUF/tree/f9f88ac3e234be915e23811a6d28ea287bdb927e";

/// Where Homebrew puts it. An app opened from Finder does not get the Terminal's `PATH`.
const PROGRAMS: [&str; 2] = [
    "/opt/homebrew/bin/llama-server",
    "/usr/local/bin/llama-server",
];

/// Loading takes about 10 seconds on an M1 with 8 GB. The first start of a downloaded program
/// took 20 more (docs/spikes/downloaded-llama-server.md).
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
        self.provider_from(&Parts::of_this_mac()?, stop)
    }

    fn provider_from(&self, parts: &Parts, stop: &AtomicBool) -> anyhow::Result<Provider> {
        let mut slot = self.server.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(server) = slot.as_ref()
            && server.is_running()
        {
            return Ok(server.provider());
        }
        // The old one goes first: two would not fit in 8 GB of memory.
        *slot = None;
        let server = Server::start(&parts.find(stop)?, stop)?;
        Ok(slot.insert(server).provider())
    }

    /// Frees the memory. The next run that needs Qwen starts it again.
    pub fn stop(&self) {
        *self.server.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Stops Qwen and deletes what the app downloaded for it. Stop the download first.
    #[allow(dead_code, reason = "for the Remove button, #200")]
    pub fn remove_downloads(&self) -> anyhow::Result<()> {
        self.remove_downloads_of(&Parts::of_this_mac()?)
    }

    fn remove_downloads_of(&self, parts: &Parts) -> anyhow::Result<()> {
        // Held to the end, so no run starts Qwen from files that are being deleted.
        let mut slot = self.server.lock().unwrap_or_else(PoisonError::into_inner);
        *slot = None;
        let files = [&parts.program, &parts.model, &parts.vision].map(ModelFile::clone);
        qwen_files::remove(&files, &parts.folders).map_err(|err| match err {
            ModelFileError::NotOwnFolder => anyhow!(parts.link_text()),
            _ => anyhow!("The AI's files could not be deleted. Restart the app and try again"),
        })
    }
}

/// What is missing on this Mac for Qwen, in words for Settings; `None` if nothing is. Quick, as
/// Settings asks each time it is drawn: a file never checked before counts as here.
pub fn what_is_missing() -> Option<String> {
    match Parts::of_this_mac() {
        Ok(parts) => parts.missing(),
        Err(err) => Some(err.to_string()),
    }
}

/// What Qwen needs, and where it can be.
struct Parts {
    homebrew: Vec<PathBuf>,
    /// The archive with our own `llama-server`.
    program: ModelFile,
    model: ModelFile,
    /// The part that reads pictures.
    vision: ModelFile,
    folders: ModelFolders,
}

/// Checked and ready to start.
struct ModelFiles {
    program: PathBuf,
    /// Our own download, not Homebrew's.
    is_downloaded: bool,
    model: PathBuf,
    vision: PathBuf,
}

impl Parts {
    fn of_this_mac() -> anyhow::Result<Parts> {
        let [model, vision] = qwen_files::qwen_files();
        Ok(Parts {
            homebrew: PROGRAMS.map(PathBuf::from).to_vec(),
            program: qwen_files::llama_server(),
            model,
            vision,
            folders: model_folders()?,
        })
    }

    /// Takes about 11 seconds if the user's files were never checked, or have changed.
    fn find(&self, stop: &AtomicBool) -> anyhow::Result<ModelFiles> {
        let homebrew = self.homebrew_program();
        let is_downloaded = homebrew.is_none();
        let program = match homebrew {
            Some(program) => Place::Here(program),
            None => find_program(&self.program, &self.folders, stop)
                .map_err(|err| self.cannot_start(err))?,
        };
        let Place::Here(program) = program else {
            bail!(NO_PROGRAM);
        };
        let model = self.find_file(&self.model, stop)?;
        let vision = self.find_file(&self.vision, stop)?;
        match (model, vision) {
            (Place::Here(model), Place::Here(vision)) => Ok(ModelFiles {
                program,
                is_downloaded,
                model,
                vision,
            }),
            (Place::Here(_), _) => bail!(self.files_text(&[&self.vision])),
            (_, Place::Here(_)) => bail!(self.files_text(&[&self.model])),
            _ => bail!(self.files_text(&[&self.model, &self.vision])),
        }
    }

    fn find_file(&self, file: &ModelFile, stop: &AtomicBool) -> anyhow::Result<Place> {
        qwen_files::find(file, &self.folders, stop).map_err(|err| match err {
            ModelFileError::Unreadable => anyhow!(self.unreadable_text(file)),
            err => self.cannot_start(err),
        })
    }

    fn missing(&self) -> Option<String> {
        if self.homebrew_program().is_none() && !has_program(&self.program, &self.folders) {
            return Some(NO_PROGRAM.to_string());
        }
        let mut missing = Vec::new();
        for file in [&self.model, &self.vision] {
            match find_known(file, &self.folders) {
                Ok(Some(Place::Missing { .. })) => missing.push(file),
                Ok(_) => {}
                Err(_) => return Some(self.unreadable_text(file)),
            }
        }
        (!missing.is_empty()).then(|| self.files_text(&missing))
    }

    fn homebrew_program(&self) -> Option<PathBuf> {
        self.homebrew.iter().find(|path| path.is_file()).cloned()
    }

    /// What to do about `missing`: files that are not there, or are not the tested ones.
    fn files_text(&self, missing: &[&ModelFile]) -> String {
        let dir = &self.folders.user;
        let names: Vec<&str> = missing.iter().map(|file| file.name.as_str()).collect();
        let names = names.join(" and ");
        let dir_text = dir.display();
        if missing.iter().any(|file| dir.join(&file.name).exists()) {
            return format!(
                "The AI's files in {dir_text} are not the ones this app needs. Put {names} from {MODEL_PAGE} there"
            );
        }
        format!(
            "The AI's files are not on this Mac yet. Put {names} from {MODEL_PAGE} in {dir_text}"
        )
    }

    fn unreadable_text(&self, file: &ModelFile) -> String {
        format!(
            "The app can't read {} in {}. Allow reading it in Finder (File > Get Info), or put a new copy there from {MODEL_PAGE}",
            file.name,
            self.folders.user.display()
        )
    }

    fn link_text(&self) -> String {
        format!(
            "A link joins the app's folder {} with another folder. Delete only the link and try again",
            self.folders.downloads.display()
        )
    }

    fn cannot_start(&self, err: ModelFileError) -> anyhow::Error {
        match err {
            ModelFileError::NotOwnFolder => anyhow!(self.link_text()),
            ModelFileError::Stopped => anyhow!("Stopped while the AI was starting"),
            ModelFileError::DiskFull => anyhow!(
                "The AI on this Mac can't start: the disk is full. Free up some space and try again"
            ),
            // Homebrew's program comes first, so this helps also if the archive stays broken.
            ModelFileError::Damaged | ModelFileError::BadArchive => anyhow!(
                "The downloaded program llama.cpp can't be used. To install it another way, run this in Terminal: brew install llama.cpp"
            ),
            _ => anyhow!(
                "The AI on this Mac can't start: the app can't open its files. Restart the app and try again"
            ),
        }
    }
}

#[cfg(not(test))]
fn model_folders() -> anyhow::Result<ModelFolders> {
    let home = dirs::home_dir().context("cannot find your home folder")?;
    let mut folders = ModelFolders::new(&crate::settings::app_dir()?, &home);
    if let Some(dir) = std::env::var_os(MODEL_DIR_ENV) {
        folders.user = PathBuf::from(dir);
    }
    Ok(folders)
}

/// No test may touch the real files, or start the real Qwen: it would take the computer's memory.
#[cfg(test)]
fn model_folders() -> anyhow::Result<ModelFolders> {
    let nowhere = Path::new("/no-such-folder");
    Ok(ModelFolders::new(nowhere, nowhere))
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
        server.wait_until_ready(port, files.is_downloaded, stop)?;
        Ok(server)
    }

    fn wait_until_ready(
        &self,
        port: u16,
        is_downloaded: bool,
        stop: &AtomicBool,
    ) -> anyhow::Result<()> {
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
                // Homebrew's is made for this Mac, and comes first once it is there.
                let other_way = if is_downloaded {
                    ". If that doesn't help, run this in Terminal: brew install llama.cpp"
                } else {
                    ""
                };
                bail!(
                    "The AI on this Mac stopped while it was starting. Close some apps and try again{other_way}"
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
    use std::os::unix::fs::PermissionsExt as _;
    use tempfile::TempDir;

    fn files(program: &str) -> ModelFiles {
        ModelFiles {
            program: PathBuf::from(program),
            is_downloaded: false,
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
        assert!(!err.to_string().contains("brew"));
    }

    #[test]
    fn a_downloaded_program_that_stops_by_itself_has_another_way() {
        let downloaded = ModelFiles {
            is_downloaded: true,
            ..files("/usr/bin/false")
        };
        let err = Server::start(&downloaded, &AtomicBool::new(false));
        let text = err.err().unwrap().to_string();
        assert!(text.contains("brew install llama.cpp"), "{text}");
    }

    #[test]
    fn the_address_is_the_one_in_the_readme() {
        assert!(include_str!("../../../README.md").contains(MODEL_PAGE));
    }

    #[test]
    fn the_stop_button_ends_the_wait() {
        let stop = AtomicBool::new(true);
        // Runs for ever with any arguments, and never answers.
        let err = Server::start(&files("/usr/bin/yes"), &stop).err().unwrap();
        assert!(err.to_string().contains("Stopped"));
    }

    /// Answers like `llama-server`, but slowly the first time, and writes down its process and key.
    const MADE_UP_PROGRAM: &str = r#"#!/usr/bin/perl
use IO::Socket::INET;
my %given = @ARGV[0 .. $#ARGV - 1];
open(my $input, '<', $given{'--api-key-file'}) or die;
my $key = <$input>;
open(my $log, '>>', $given{'--model'} . '.log') or die;
print $log "$$ $key";
close $log;
sleep 1;
my $server = IO::Socket::INET->new(
    LocalAddr => $given{'--host'}, LocalPort => $given{'--port'}, Listen => 5) or die;
while (my $client = $server->accept) {
    while (<$client>) { last if $_ eq "\r\n"; }
    print $client "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
}
"#;

    /// All of it made up and tiny, in a folder with a space, as in "Application Support".
    struct MadeUp {
        dir: TempDir,
        parts: Parts,
    }

    impl MadeUp {
        /// The program is downloaded but not unpacked. The user has the model's two files.
        fn new() -> MadeUp {
            let dir = TempDir::new().unwrap();
            let folders = ModelFolders::new(&dir.path().join("App Support"), dir.path());
            fs::create_dir_all(&folders.downloads).unwrap();
            fs::create_dir_all(&folders.user).unwrap();

            let unpacked = dir.path().join("llama-b10964");
            fs::create_dir(&unpacked).unwrap();
            fs::write(unpacked.join("LICENSE"), "made up").unwrap();
            let program = unpacked.join("llama-server");
            fs::write(&program, MADE_UP_PROGRAM).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            let packed = Command::new("/usr/bin/tar")
                // Without macOS's extra files, which the real archive doesn't have either.
                .env("COPYFILE_DISABLE", "1")
                .arg("-czf")
                .arg(folders.downloads.join("program.tar.gz"))
                .arg("-C")
                .arg(dir.path())
                .arg("llama-b10964")
                .status()
                .unwrap();
            assert!(packed.success());

            fs::write(folders.user.join("model.gguf"), "model").unwrap();
            fs::write(folders.user.join("vision.gguf"), "vision").unwrap();
            let parts = Parts {
                homebrew: vec![dir.path().join("homebrew")],
                program: model_file(&folders.downloads.join("program.tar.gz")),
                model: model_file(&folders.user.join("model.gguf")),
                vision: model_file(&folders.user.join("vision.gguf")),
                folders,
            };
            MadeUp { dir, parts }
        }

        fn find(&self) -> anyhow::Result<ModelFiles> {
            self.parts.find(&AtomicBool::new(false))
        }

        /// The process and the key of each start, oldest first.
        fn starts(&self) -> Vec<(String, String)> {
            let log = fs::read_to_string(self.parts.folders.user.join("model.gguf.log")).unwrap();
            log.lines()
                .map(|line| line.split_once(' ').unwrap())
                .map(|(pid, key)| (pid.to_string(), key.to_string()))
                .collect()
        }
    }

    /// `path` as a file the app could download, with the checksum it has now.
    fn model_file(path: &Path) -> ModelFile {
        let sum = Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(path)
            .output()
            .unwrap();
        ModelFile {
            name: path.file_name().unwrap().to_str().unwrap().to_string(),
            url: "http://127.0.0.1:1/".to_string(),
            size: fs::metadata(path).unwrap().len(),
            sha256: String::from_utf8(sum.stdout).unwrap()[..64].to_string(),
        }
    }

    #[test]
    fn a_downloaded_program_is_unpacked_started_and_stopped() {
        let made_up = MadeUp::new();
        let model = LocalModel::default();
        let stop = AtomicBool::new(false);

        model.provider_from(&made_up.parts, &stop).unwrap();
        let (first, first_key) = made_up.starts().remove(0);
        assert!(is_alive(&first));
        // Still running, so it is not started again.
        model.provider_from(&made_up.parts, &stop).unwrap();
        assert_eq!(made_up.starts().len(), 1);

        model.stop();
        assert!(!is_alive(&first));

        model.provider_from(&made_up.parts, &stop).unwrap();
        let (second, second_key) = made_up.starts().remove(1);
        assert_ne!(first_key, second_key);

        // What the app does when it ends.
        drop(model);
        assert!(!is_alive(&second));
    }

    #[test]
    fn remove_stops_qwen_and_leaves_the_users_files() {
        let made_up = MadeUp::new();
        let model = LocalModel::default();
        let stop = AtomicBool::new(false);
        model.provider_from(&made_up.parts, &stop).unwrap();
        let (pid, _) = made_up.starts().remove(0);

        model.remove_downloads_of(&made_up.parts).unwrap();

        assert!(!is_alive(&pid));
        let message = made_up.parts.missing().unwrap();
        assert!(message.contains("brew install llama.cpp"), "{message}");
        assert!(made_up.parts.folders.user.join("model.gguf").exists());
        assert!(made_up.parts.folders.user.join("vision.gguf").exists());
        assert!(model.provider_from(&made_up.parts, &stop).is_err());
    }

    #[test]
    fn homebrews_program_comes_first() {
        let made_up = MadeUp::new();
        let homebrew = made_up.dir.path().join("homebrew");
        fs::write(&homebrew, "").unwrap();

        let found = made_up.find().unwrap();
        assert_eq!(found.program, homebrew);
        assert!(!found.is_downloaded);
        // Ours is not even unpacked.
        let unpacked = made_up.parts.folders.downloads.join("llama-b10964");
        assert!(!unpacked.exists());
    }

    #[test]
    fn a_missing_program_or_file_says_what_to_do() {
        let made_up = MadeUp::new();
        let folders = &made_up.parts.folders;
        assert_eq!(made_up.parts.missing(), None);
        let message = || {
            let message = made_up.parts.missing().unwrap();
            // A run says the same as Settings.
            assert_eq!(made_up.find().err().unwrap().to_string(), message);
            message
        };

        fs::remove_file(folders.user.join("vision.gguf")).unwrap();
        // The other file is checked by the run, so Settings knows it from here on.
        let text = message();
        assert!(text.contains("not on this Mac yet"), "{text}");
        assert!(text.contains("Put vision.gguf from https"), "{text}");

        fs::remove_file(folders.user.join("model.gguf")).unwrap();
        let text = message();
        assert!(text.contains("model.gguf and vision.gguf"), "{text}");

        fs::remove_dir_all(folders.downloads.join("llama-b10964")).unwrap();
        fs::remove_file(folders.downloads.join("program.tar.gz")).unwrap();
        let text = message();
        assert!(text.contains("brew install llama.cpp"), "{text}");
    }

    #[test]
    fn a_changed_file_is_not_used() {
        let made_up = MadeUp::new();
        assert!(made_up.find().unwrap().is_downloaded);
        fs::write(made_up.parts.folders.user.join("model.gguf"), "other").unwrap();

        // Settings doesn't read the file, so it can't know before a run has.
        assert_eq!(made_up.parts.missing(), None);
        let text = made_up.find().err().unwrap().to_string();

        assert!(text.contains("not the ones this app needs"), "{text}");
        assert!(text.contains("model.gguf from"), "{text}");
        assert_eq!(made_up.parts.missing(), Some(text));
    }

    #[test]
    fn a_file_that_cannot_be_read_says_so() {
        let made_up = MadeUp::new();
        let vision = made_up.parts.folders.user.join("vision.gguf");
        fs::set_permissions(&vision, fs::Permissions::from_mode(0o000)).unwrap();

        let text = made_up.find().err().unwrap().to_string();

        assert!(text.contains("can't read vision.gguf"), "{text}");
        assert_eq!(made_up.parts.missing(), Some(text));
    }

    #[test]
    fn a_link_in_the_way_of_removing_says_what_to_do() {
        let made_up = MadeUp::new();
        let downloads = &made_up.parts.folders.downloads;
        fs::remove_dir_all(downloads).unwrap();
        std::os::unix::fs::symlink(&made_up.parts.folders.user, downloads).unwrap();

        let removed = LocalModel::default().remove_downloads_of(&made_up.parts);

        let text = removed.err().unwrap().to_string();
        assert!(text.contains("Delete only the link"), "{text}");
        assert!(made_up.parts.folders.user.join("model.gguf").exists());
    }

    #[test]
    fn a_problem_with_the_files_is_said_in_plain_words() {
        let parts = MadeUp::new().parts;
        let denied = std::io::Error::from_raw_os_error(13);
        for (err, next_step) in [
            (ModelFileError::Damaged, "brew install llama.cpp"),
            (ModelFileError::BadArchive, "brew install llama.cpp"),
            (ModelFileError::DiskFull, "Free up some space"),
            (ModelFileError::NotOwnFolder, "Delete only the link"),
            (ModelFileError::Io(denied), "Restart the app"),
        ] {
            let internal = err.to_string();
            let text = parts.cannot_start(err).to_string();
            assert!(text.contains(next_step), "{text}");
            assert!(!text.contains("os error"), "{text}");
            // Core's own words are for logs. "the disk is full" is plain enough for both.
            assert!(!text.contains(&internal) || internal == "the disk is full");
        }
    }

    #[test]
    fn the_stop_button_ends_the_check_of_the_files() {
        let made_up = MadeUp::new();
        let err = made_up.parts.find(&AtomicBool::new(true)).err().unwrap();
        assert!(err.to_string().contains("Stopped"), "{err}");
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
