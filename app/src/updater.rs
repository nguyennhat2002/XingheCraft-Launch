use crate::Capabilities;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};
use xinghe_launcher::{
    backend,
    model::{self, Asset, Release},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MsiExit {
    Success,
    RebootRequired,
    Failure(i32),
}

pub fn classify_msi_exit(code: i32) -> MsiExit {
    match code {
        0 => MsiExit::Success,
        1641 | 3010 => MsiExit::RebootRequired,
        code => MsiExit::Failure(code),
    }
}

fn valid_sha256(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn require_sha256(asset: &Asset) -> Result<&str, String> {
    asset
        .sha256
        .as_deref()
        .filter(|digest| valid_sha256(digest))
        .ok_or_else(|| "Installer metadata must include a valid SHA256 digest.".into())
}

fn select_update(mut releases: Vec<Release>, current: &str) -> Result<Option<Release>, String> {
    let mut compatible = false;
    let mut verified = false;
    for release in releases.drain(..) {
        if let Some(asset) = backend::select_asset(&release, "msi") {
            compatible = true;
            if asset.sha256.as_deref().is_some_and(valid_sha256) {
                verified = true;
                if model::is_newer(&release.tag, current) {
                    return Ok(Some(release));
                }
            }
        }
    }
    if compatible && verified {
        Ok(None)
    } else {
        Err(
            "No compatible Xinghe Windows x64 MSI release with a valid SHA256 digest was found."
                .into(),
        )
    }
}

fn run_install_with(
    path: &std::path::Path,
    install: impl FnOnce(&std::path::Path) -> Result<i32, String>,
    relaunch: impl FnOnce() -> Result<(), String>,
) -> Result<MsiExit, String> {
    let outcome = classify_msi_exit(install(path)?);
    match outcome {
        MsiExit::Success => {
            relaunch().map_err(|e| {
                format!("Update installed but Xinghe Launcher could not restart: {e}")
            })?;
            Ok(outcome)
        }
        MsiExit::RebootRequired => Ok(outcome),
        MsiExit::Failure(code) => Err(format!("Xinghe Launcher installer exited with {code}.")),
    }
}

#[derive(Clone, Debug)]
struct CacheIdentity {
    repo: String,
    tag: String,
    asset_url: String,
    asset_name: String,
    digest: Option<String>,
}

impl CacheIdentity {
    fn new(repo: &str, release: &Release, asset: &Asset) -> Self {
        Self {
            repo: repo.into(),
            tag: release.tag.clone(),
            asset_url: asset.url.clone(),
            asset_name: asset.name.clone(),
            digest: asset.sha256.clone(),
        }
    }

    fn id(&self) -> String {
        let mut hash = Sha256::new();
        for field in [&self.repo, &self.tag, &self.asset_url, &self.asset_name] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
        match &self.digest {
            Some(digest) => {
                hash.update([1]);
                hash.update((digest.len() as u64).to_le_bytes());
                hash.update(digest.as_bytes());
            }
            None => hash.update([0]),
        }
        format!("{:x}", hash.finalize())
    }

    fn path(&self, data: &Path) -> PathBuf {
        data.join("updates").join(format!("{}.msi", self.id()))
    }
}

fn verify_installer(path: &Path, asset: &Asset) -> Result<(), String> {
    let expected = require_sha256(asset)?;
    let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Cached installer is not a regular file.".into());
    }
    if asset.size > 0 && metadata.len() != asset.size {
        return Err(format!(
            "Installer size mismatch: expected {}, got {}.",
            asset.size,
            metadata.len()
        ));
    }
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
        return Err("SHA256 mismatch; package was not installed.".into());
    }
    Ok(())
}

fn obtain_cached_installer(
    identity: &CacheIdentity,
    asset: &Asset,
    data: &Path,
    download: impl FnOnce(&Asset, &Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    require_sha256(asset)?;
    let updates = data.join("updates");
    std::fs::create_dir_all(&updates).map_err(|e| e.to_string())?;
    let cached = identity.path(data);
    if cached.exists() {
        match verify_installer(&cached, asset) {
            Ok(()) => return Ok(cached),
            Err(_) => std::fs::remove_file(&cached).map_err(|e| e.to_string())?,
        }
    }

    let temp = tempfile::Builder::new()
        .prefix(".xinghe-update-")
        .suffix(".msi.tmp")
        .tempfile_in(&updates)
        .map_err(|e| e.to_string())?;
    download(asset, temp.path())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    verify_installer(temp.path(), asset)?;
    temp.persist(&cached)
        .map(|_| cached.clone())
        .map_err(|e| e.error.to_string())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    Available,
    Downloading,
    Ready,
    Installing,
    Restarting,
    RestartRequired,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdaterEvent {
    Checked { has_update: bool },
    Downloaded,
    Installed { reboot_required: bool },
    Failed { message: String },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Worker {
    Check(u64),
    Download(u64),
    Install(u64),
}

enum Completion {
    Checked {
        generation: u64,
        result: Result<Option<Release>, String>,
    },
    Downloaded {
        generation: u64,
        result: Result<PathBuf, String>,
    },
    Installed {
        generation: u64,
        result: Result<MsiExit, String>,
    },
}

type CheckFetch =
    dyn FnOnce(String, String, Option<String>) -> Result<Option<Release>, String> + Send;

struct CheckRequest {
    repo: String,
    track: String,
    pinned: Option<String>,
    fetch: Box<CheckFetch>,
}

fn validate_repo(repo: &str) -> Result<&str, String> {
    let Some((owner, name)) = repo.split_once('/') else {
        return Err("Enter a valid owner/repository.".into());
    };
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || owner
            .bytes()
            .chain(name.bytes())
            .any(|b| !(b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
    {
        return Err("Repository must be an owner/repository pair.".into());
    }
    Ok(repo)
}

fn validate_asset(asset: &Asset, repo: &str) -> Result<(), String> {
    require_sha256(asset)?;
    let prefix = format!("https://github.com/{repo}/releases/download/");
    let url = reqwest::Url::parse(&asset.url).map_err(|e| e.to_string())?;
    let segments: Vec<_> = url.path_segments().map_or(Vec::new(), |s| s.collect());
    if !asset.url.starts_with(&prefix)
        || asset.url.contains("..")
        || asset.url.contains('\\')
        || asset.url.contains('%')
        || url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || segments.len() != 6
        || segments[0] != repo.split_once('/').unwrap().0
        || segments[1] != repo.split_once('/').unwrap().1
        || !asset.name.to_ascii_lowercase().contains("xinghe-launcher")
    {
        return Err("Release asset does not match the configured Xinghe repository.".into());
    }
    Ok(())
}

fn update_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .https_only(true)
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .redirect(reqwest::redirect::Policy::custom(
            xinghe_launcher::redirect_action,
        ))
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

fn fetch_latest(
    repo: String,
    track: String,
    pinned: Option<String>,
) -> Result<Option<Release>, String> {
    let client = update_client()?;
    let url = if track == "pinned" {
        let tag = pinned.ok_or("No Xinghe release tag is pinned")?;
        let mut url = reqwest::Url::parse(&format!(
            "https://api.github.com/repos/{repo}/releases/tags/"
        ))
        .map_err(|e| e.to_string())?;
        url.path_segments_mut()
            .map_err(|_| "Invalid GitHub URL")?
            .pop_if_empty()
            .push(&tag);
        url.to_string()
    } else {
        format!("https://api.github.com/repos/{repo}/releases?per_page=30")
    };
    let value: serde_json::Value = client
        .get(url)
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.json())
        .map_err(|e| e.to_string())?;
    let values: Vec<serde_json::Value> = if value.is_array() {
        serde_json::from_value(value).map_err(|e| e.to_string())?
    } else {
        vec![value]
    };
    let mut releases = Vec::new();
    for value in values {
        if value["draft"] == true {
            continue;
        }
        let prerelease = value["prerelease"].as_bool().unwrap_or(true);
        if track == "nightly" && !prerelease
            || track != "nightly" && track != "pinned" && prerelease
        {
            continue;
        }
        let tag = value["tag_name"].as_str().unwrap_or_default();
        if tag.is_empty() {
            continue;
        }
        let assets = value["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|asset| {
                let name = asset["name"].as_str()?;
                let url = asset["browser_download_url"].as_str()?;
                let digest = match asset["digest"].as_str() {
                    None => None,
                    Some(digest) => {
                        let digest = digest.strip_prefix("sha256:")?;
                        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return None;
                        }
                        Some(digest.to_owned())
                    }
                };
                Some(Asset {
                    name: name.to_owned(),
                    url: url.to_owned(),
                    size: asset["size"].as_u64().unwrap_or(0),
                    sha256: digest,
                })
            })
            .collect();
        releases.push(Release {
            tag: tag.to_owned(),
            notes: value["body"].as_str().unwrap_or_default().to_owned(),
            published_at: value["published_at"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            url: value["html_url"].as_str().unwrap_or_default().to_owned(),
            prerelease,
            assets,
        });
    }
    select_update(releases, env!("CARGO_PKG_VERSION"))
}

#[cfg(windows)]
fn install_msi(path: &Path) -> Result<i32, String> {
    use std::os::windows::process::CommandExt;
    let path = path.to_string_lossy();
    let status = std::process::Command::new("msiexec.exe")
        .args(["/i", path.as_ref(), "/passive", "/norestart"])
        .creation_flags(0x08000000)
        .status()
        .map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(-1))
}

#[cfg(windows)]
fn launch_after_update() -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(executable)
        .arg("--after-update")
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub struct Updater {
    capabilities: Capabilities,
    tx: Sender<Completion>,
    rx: Receiver<Completion>,
    active: Option<Worker>,
    queued_check: Option<CheckRequest>,
    generation: u64,
    phase: Phase,
    release: Option<Release>,
    pub status: String,
    dismissed: bool,
    download: Option<PathBuf>,
}

impl Updater {
    pub fn new(capabilities: Capabilities) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            capabilities,
            tx,
            rx,
            active: None,
            queued_check: None,
            generation: 0,
            phase: Phase::Idle,
            release: None,
            status: String::new(),
            dismissed: false,
            download: None,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn has_update(&self) -> bool {
        self.release.is_some() && !self.dismissed
    }

    pub fn release_tag(&self) -> Option<&str> {
        self.release.as_ref().map(|release| release.tag.as_str())
    }

    pub fn can_prepare(&self) -> bool {
        self.has_update()
            && self.download.is_none()
            && !self.busy()
            && !matches!(self.phase, Phase::Ready | Phase::RestartRequired)
    }

    pub fn can_restart(&self) -> bool {
        self.download.is_some()
            && !self.busy()
            && !matches!(self.phase, Phase::RestartRequired | Phase::Restarting)
    }

    pub fn dismiss(&mut self) {
        if !self.has_update()
            || self.busy()
            || self.download.is_some()
            || self.phase == Phase::RestartRequired
        {
            return;
        }
        self.dismissed = true;
        self.release = None;
    }

    fn busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Checking | Phase::Downloading | Phase::Installing
        )
    }

    fn next_generation(&mut self) -> Result<u64, String> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or("Updater generation exhausted.")?;
        Ok(self.generation)
    }

    fn failed(&mut self, message: String) -> UpdaterEvent {
        self.phase = Phase::Failed;
        self.status = message.clone();
        UpdaterEvent::Failed { message }
    }

    pub fn check(&mut self, repo: &str, track: &str, pinned: Option<&str>) -> Result<bool, String> {
        self.check_with(repo, track, pinned, |repo, track, pinned| {
            fetch_latest(repo, track, pinned)
        })
    }

    fn check_with(
        &mut self,
        repo: &str,
        track: &str,
        pinned: Option<&str>,
        fetch: impl FnOnce(String, String, Option<String>) -> Result<Option<Release>, String>
        + Send
        + 'static,
    ) -> Result<bool, String> {
        self.capabilities.require_network()?;
        if self.download.is_some() || matches!(self.phase, Phase::Ready | Phase::RestartRequired) {
            return Ok(false);
        }
        let request = CheckRequest {
            repo: repo.to_owned(),
            track: track.to_owned(),
            pinned: pinned.map(str::to_owned),
            fetch: Box::new(fetch),
        };
        if matches!(self.active, Some(Worker::Check(_))) {
            self.queued_check = Some(request);
            return Ok(false);
        }
        if self.busy() {
            return Ok(false);
        }
        self.start_check(request)?;
        Ok(true)
    }

    fn start_check(&mut self, request: CheckRequest) -> Result<(), String> {
        let CheckRequest {
            repo,
            track,
            pinned,
            fetch,
        } = request;
        match validate_repo(&repo) {
            Ok(_) => {}
            Err(error) => {
                self.phase = Phase::Failed;
                self.status = error.clone();
                self.release = None;
                self.download = None;
                self.dismissed = false;
                return Err(error);
            }
        }
        let generation = self.next_generation()?;
        self.active = Some(Worker::Check(generation));
        self.phase = Phase::Checking;
        self.release = None;
        self.download = None;
        self.dismissed = false;
        self.status = "Checking Xinghe Launcher releases…".into();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Completion::Checked {
                generation,
                result: fetch(repo, track, pinned),
            });
        });
        Ok(())
    }

    pub fn prepare(&mut self, repo: &str, data: &Path) -> Result<bool, String> {
        self.prepare_with(repo, data, move |asset, temp| {
            backend::download_asset(asset, temp, &backend::TransferControl::default(), |_, _| {})
        })
    }

    fn prepare_with(
        &mut self,
        repo: &str,
        data: &Path,
        download: impl FnOnce(&Asset, &Path) -> Result<(), String> + Send + 'static,
    ) -> Result<bool, String> {
        self.capabilities.require_network()?;
        self.capabilities.require_persistence()?;
        if self.busy() || self.download.is_some() || self.phase == Phase::RestartRequired {
            return Ok(false);
        }
        let release = self
            .release
            .clone()
            .ok_or("No Xinghe Launcher update is available.")?;
        let asset = backend::select_asset(&release, "msi")
            .cloned()
            .ok_or("No compatible Windows installer.")?;
        let repo = validate_repo(repo)?;
        validate_asset(&asset, repo)?;
        let identity = CacheIdentity::new(repo, &release, &asset);
        let data = data.to_path_buf();
        let generation = self.next_generation()?;
        self.active = Some(Worker::Download(generation));
        self.phase = Phase::Downloading;
        self.status = "Downloading Xinghe Launcher update…".into();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = obtain_cached_installer(&identity, &asset, &data, download);
            let _ = tx.send(Completion::Downloaded { generation, result });
        });
        Ok(true)
    }

    pub fn restart(&mut self) -> Result<bool, String> {
        #[cfg(windows)]
        {
            self.restart_with(install_msi, launch_after_update)
        }
        #[cfg(not(windows))]
        {
            Err("Self-update is supported only on Windows.".into())
        }
    }

    fn restart_with(
        &mut self,
        install: impl FnOnce(&Path) -> Result<i32, String> + Send + 'static,
        relaunch: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) -> Result<bool, String> {
        self.capabilities.require_package_mutation()?;
        if self.busy() || self.phase == Phase::RestartRequired {
            return Ok(false);
        }
        let path = self
            .download
            .clone()
            .ok_or("The update download is not ready yet.")?;
        let generation = self.next_generation()?;
        self.active = Some(Worker::Install(generation));
        self.phase = Phase::Installing;
        self.status = "Installing Xinghe Launcher update…".into();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = run_install_with(&path, install, relaunch);
            let _ = tx.send(Completion::Installed { generation, result });
        });
        Ok(true)
    }

    pub fn tick(&mut self) -> Vec<UpdaterEvent> {
        let mut events = Vec::new();
        while let Ok(completion) = self.rx.try_recv() {
            if let Some(event) = self.apply(completion) {
                events.push(event);
            }
        }
        events
    }

    fn apply(&mut self, completion: Completion) -> Option<UpdaterEvent> {
        let (worker, generation) = match completion {
            Completion::Checked { generation, .. } => (Worker::Check(generation), generation),
            Completion::Downloaded { generation, .. } => (Worker::Download(generation), generation),
            Completion::Installed { generation, .. } => (Worker::Install(generation), generation),
        };
        if self.active != Some(worker) || self.generation != generation {
            return None;
        }
        self.active = None;
        if matches!(completion, Completion::Checked { .. })
            && let Some(request) = self.queued_check.take()
        {
            if let Err(error) = self.start_check(request) {
                return Some(self.failed(error));
            }
            return None;
        }
        match completion {
            Completion::Checked { result, .. } => match result {
                Ok(Some(release))
                    if backend::select_asset(&release, "msi").is_some()
                        && model::is_newer(&release.tag, env!("CARGO_PKG_VERSION")) =>
                {
                    self.phase = Phase::Available;
                    self.status = format!("Xinghe Launcher {} is available.", release.tag);
                    self.release = Some(release);
                    self.dismissed = false;
                    Some(UpdaterEvent::Checked { has_update: true })
                }
                Ok(_) => {
                    self.phase = Phase::Idle;
                    self.release = None;
                    self.status = format!(
                        "Xinghe Launcher {} is up to date.",
                        env!("CARGO_PKG_VERSION")
                    );
                    Some(UpdaterEvent::Checked { has_update: false })
                }
                Err(error) => Some(self.failed(error)),
            },
            Completion::Downloaded { result, .. } => match result {
                Ok(path) => {
                    self.download = Some(path);
                    self.phase = Phase::Ready;
                    self.status = "Update downloaded. Restart to install it.".into();
                    Some(UpdaterEvent::Downloaded)
                }
                Err(error) => Some(self.failed(error)),
            },
            Completion::Installed { result, .. } => match result {
                Ok(MsiExit::Success) => {
                    self.phase = Phase::Restarting;
                    self.status = "Update installed. Restarting Xinghe Launcher…".into();
                    Some(UpdaterEvent::Installed {
                        reboot_required: false,
                    })
                }
                Ok(MsiExit::RebootRequired) => {
                    self.phase = Phase::RestartRequired;
                    self.status =
                        "Update installed. Restart your computer to finish the update.".into();
                    Some(UpdaterEvent::Installed {
                        reboot_required: true,
                    })
                }
                Err(error) => Some(self.failed(error)),
                Ok(MsiExit::Failure(code)) => {
                    Some(self.failed(format!("Xinghe Launcher installer exited with {code}.")))
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Capabilities;
    use std::{
        cell::Cell,
        path::PathBuf,
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };
    use xinghe_launcher::allowed_redirect;

    fn wait_phase(updater: &mut Updater, phase: Phase) -> Vec<UpdaterEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let events = updater.tick();
            if updater.phase() == phase {
                return events;
            }
            assert!(Instant::now() < deadline, "updater did not reach {phase:?}");
            thread::yield_now();
        }
    }

    fn ready_updater() -> Updater {
        let mut updater = Updater::new(Capabilities::ordinary(false));
        updater
            .check_with("owner/launcher", "stable", None, |_, _, _| {
                Ok(Some(release("v99.0.0")))
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Available);
        updater
    }

    fn downloaded_updater() -> (Updater, tempfile::TempDir) {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with("owner/launcher", data.path(), |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);
        (updater, data)
    }

    fn release(tag: &str) -> Release {
        Release {
            tag: tag.into(),
            notes: String::new(),
            published_at: String::new(),
            url: String::new(),
            prerelease: false,
            assets: vec![Asset {
                name: "xinghe-launcher-windows-x64.msi".into(),
                url: format!(
                    "https://github.com/owner/launcher/releases/download/{tag}/xinghe-launcher-windows-x64.msi"
                ),
                size: 3,
                sha256: Some(
                    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
                ),
            }],
        }
    }

    #[test]
    fn redirects_stay_on_https_github_hosts() {
        let github = reqwest::Url::parse("https://github.com/owner/launcher").unwrap();
        let api = reqwest::Url::parse("https://api.github.com/repos/owner/launcher").unwrap();
        let asset = reqwest::Url::parse(
            "https://release-assets.githubusercontent.com/github-production-release-asset/123?token=abc",
        )
        .unwrap();
        assert!(allowed_redirect(&github, &asset));
        assert!(allowed_redirect(&api, &github));

        for url in [
            "https://evil.example/asset",
            "http://github.com/owner/launcher",
            "https://githubusercontent.com.evil.example/asset",
            "https://user:pass@github.com/owner/launcher",
            "https://github.com:444/owner/launcher",
        ] {
            let next = reqwest::Url::parse(url).unwrap();
            assert!(!allowed_redirect(&github, &next), "{url}");
        }
    }

    #[test]
    fn m3_update_client_rejects_plaintext_urls_before_network() {
        let error = update_client()
            .unwrap()
            .get("http://127.0.0.1:1/unused")
            .send()
            .unwrap_err();
        assert!(error.is_builder(), "{error}");
    }

    #[test]
    fn m5_failed_repo_validation_clears_previous_update_offer() {
        let mut updater = Updater::new(Capabilities::ordinary(false));
        updater.release = Some(release("v99.0.0"));
        updater.dismissed = true;

        let error = updater
            .check_with("owner", "stable", None, |_, _, _| {
                panic!("invalid repo must not fetch")
            })
            .unwrap_err();

        assert!(error.contains("repository"), "{error}");
        assert_eq!(updater.phase(), Phase::Failed);
        assert!(updater.release.is_none());
        assert!(!updater.dismissed);
        assert!(!updater.has_update());
        assert!(!updater.can_prepare());
        assert!(updater.active.is_none());
    }

    #[test]
    fn diagnostic_updater_denies_check_before_fetching() {
        let mut updater = Updater::new(Capabilities::diagnostic());
        let error = updater
            .check_with("owner/launcher", "stable", None, |_, _, _| {
                panic!("diagnostic checks must not fetch releases")
            })
            .unwrap_err();
        assert!(error.contains("Network"));
        assert_eq!(updater.phase(), Phase::Idle);
        assert_eq!(updater.generation, 0);
        assert!(updater.active.is_none());
        assert!(updater.tick().is_empty());
    }

    #[test]
    fn diagnostic_updater_denies_prepare_before_creating_cache_files() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut updater = Updater::new(Capabilities::diagnostic());
        updater.release = Some(release("v99.0.0"));
        let error = updater
            .prepare_with("owner/launcher", data.path(), |_, _| {
                panic!("diagnostic updates must not download assets")
            })
            .unwrap_err();
        assert!(error.contains("Network"));
        assert_eq!(updater.phase(), Phase::Idle);
        assert_eq!(updater.generation, 0);
        assert!(updater.active.is_none());
        assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 0);
    }

    #[test]
    fn diagnostic_updater_denies_restart_before_installing_or_relaunching() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut updater = Updater::new(Capabilities::diagnostic());
        updater.download = Some(data.path().join("missing.msi"));
        updater.phase = Phase::Ready;
        let error = updater
            .restart_with(
                |_| panic!("diagnostic updates must not install packages"),
                || panic!("diagnostic updates must not launch processes"),
            )
            .unwrap_err();
        assert!(error.contains("Package"));
        assert_eq!(updater.phase(), Phase::Ready);
        assert_eq!(updater.generation, 0);
        assert!(updater.active.is_none());
    }

    #[test]
    fn classifies_msi_exit_codes() {
        assert_eq!(classify_msi_exit(0), MsiExit::Success);
        assert_eq!(classify_msi_exit(1641), MsiExit::RebootRequired);
        assert_eq!(classify_msi_exit(3010), MsiExit::RebootRequired);
        assert_eq!(classify_msi_exit(1603), MsiExit::Failure(1603));
        assert_eq!(classify_msi_exit(-1), MsiExit::Failure(-1));
    }

    #[test]
    fn filters_same_and_older_releases_before_selecting_an_update() {
        let selected = select_update(
            vec![
                release("v0.9.0"),
                release(env!("CARGO_PKG_VERSION")),
                release("v99.0.0"),
            ],
            "1.0.0",
        )
        .unwrap();
        assert_eq!(selected.unwrap().tag, "v99.0.0");

        for tag in ["v1.0.0", "v0.9.0", "not-a-version"] {
            assert!(
                select_update(vec![release(tag)], "1.0.0")
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn reports_no_compatible_release_separately_from_up_to_date() {
        let mut incompatible = release("v2.0.0");
        incompatible.assets.clear();
        assert!(select_update(vec![incompatible], "1.0.0").is_err());
    }

    #[test]
    fn relaunches_only_after_a_successful_install() {
        let path = PathBuf::from("unused.msi");
        let mut relaunched = false;
        let outcome = run_install_with(
            &path,
            |_| Ok(0),
            || {
                relaunched = true;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(outcome, MsiExit::Success);
        assert!(relaunched);

        for code in [1641, 3010] {
            let mut relaunched = false;
            let outcome = run_install_with(
                &path,
                |_| Ok(code),
                || {
                    relaunched = true;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(outcome, MsiExit::RebootRequired);
            assert!(!relaunched, "reboot-required must not trigger a relaunch");
        }
    }

    #[test]
    fn keeps_the_old_process_when_install_or_relaunch_fails() {
        let path = PathBuf::from("unused.msi");
        let mut relaunched = false;
        let error = run_install_with(
            &path,
            |_| Ok(1603),
            || {
                relaunched = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.contains("1603"));
        assert!(!relaunched);

        let error = run_install_with(
            &path,
            |_| Ok(0),
            || Err("could not start replacement".into()),
        )
        .unwrap_err();
        assert!(error.contains("could not start replacement"));
    }

    fn identity() -> CacheIdentity {
        let release = release("v2.0.0");
        CacheIdentity::new("owner/launcher", &release, &release.assets[0])
    }

    #[test]
    fn cache_identity_includes_repo_tag_url_name_and_digest() {
        let base = identity();
        assert_eq!(base.id(), identity().id());

        let mut changed = base.clone();
        changed.repo = "other/launcher".into();
        assert_ne!(base.id(), changed.id());
        changed = base.clone();
        changed.tag = "v2.0.1".into();
        assert_ne!(base.id(), changed.id());
        changed = base.clone();
        changed.asset_url.push_str("?mirror=1");
        assert_ne!(base.id(), changed.id());
        changed = base.clone();
        changed.asset_name.push_str(".backup");
        assert_ne!(base.id(), changed.id());
        changed = base.clone();
        changed.digest = None;
        assert_ne!(base.id(), changed.id());
    }

    #[test]
    fn valid_cache_is_reused_without_downloading() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let key = identity();
        let cached = key.path(data.path());
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"abc").unwrap();

        let result =
            obtain_cached_installer(&key, &release("v2.0.0").assets[0], data.path(), |_, _| {
                panic!("a valid cache must not be downloaded again")
            });
        assert_eq!(result.unwrap(), cached);
    }

    #[test]
    fn corrupt_cache_is_removed_and_replaced_after_verified_download() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let key = identity();
        let cached = key.path(data.path());
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"bad").unwrap();
        let downloads = Rc::new(Cell::new(0));

        let result = obtain_cached_installer(
            &key,
            &release("v2.0.0").assets[0],
            data.path(),
            |_, temp| {
                assert!(!cached.exists(), "corrupt cache must not remain promotable");
                downloads.set(downloads.get() + 1);
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            },
        );
        assert_eq!(result.unwrap(), cached);
        assert_eq!(downloads.get(), 1);
        assert_eq!(std::fs::read(cached).unwrap(), b"abc");
    }

    #[test]
    fn update_without_sha256_is_not_offered() {
        let mut unverified = release("v2.0.0");
        unverified.assets[0].sha256 = None;
        let error = select_update(vec![unverified], "1.0.0").unwrap_err();
        assert!(error.contains("SHA256"), "{error}");
    }

    #[test]
    fn cache_without_digest_is_rejected_before_downloading() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut asset = release("v2.0.0").assets.remove(0);
        asset.sha256 = None;
        let key = CacheIdentity::new("owner/launcher", &release("v2.0.0"), &asset);
        let error = obtain_cached_installer(&key, &asset, data.path(), |_, _| {
            panic!("an installer without SHA256 must not be downloaded")
        })
        .unwrap_err();
        assert!(error.contains("SHA256"), "{error}");
        assert!(!data.path().join("updates").exists());
    }

    #[test]
    fn failed_verification_never_promotes_the_temp_file() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let key = identity();
        let cached = key.path(data.path());
        let error = obtain_cached_installer(
            &key,
            &release("v2.0.0").assets[0],
            data.path(),
            |_, temp| std::fs::write(temp, b"bad").map_err(|e| e.to_string()),
        )
        .unwrap_err();
        assert!(error.contains("SHA256"), "{error}");
        assert!(!cached.exists());
        assert_eq!(
            std::fs::read_dir(data.path().join("updates"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn failed_temp_promotion_leaves_no_partial_cache() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let key = identity();
        let cached = key.path(data.path());
        let error = obtain_cached_installer(
            &key,
            &release("v2.0.0").assets[0],
            data.path(),
            |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())?;
                std::fs::create_dir(&cached).map_err(|e| e.to_string())
            },
        )
        .unwrap_err();
        assert!(!error.is_empty());
        assert!(
            cached.is_dir(),
            "the conflicting directory must not be overwritten"
        );
        assert_eq!(
            std::fs::read_dir(data.path().join("updates"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn each_download_uses_a_unique_temp_path() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let key = identity();
        let mut paths = Vec::new();
        for _ in 0..2 {
            obtain_cached_installer(
                &key,
                &release("v2.0.0").assets[0],
                data.path(),
                |_, temp| {
                    paths.push(temp.to_path_buf());
                    std::fs::write(temp, b"abc").map_err(|e| e.to_string())
                },
            )
            .unwrap();
            std::fs::remove_file(key.path(data.path())).unwrap();
        }
        assert_ne!(paths[0], paths[1]);
        assert!(
            paths
                .iter()
                .all(|p| p.parent() == Some(data.path().join("updates").as_path()))
        );
    }

    #[test]
    fn check_during_an_active_check_queues_only_the_latest_request() {
        let mut updater = Updater::new(Capabilities::ordinary(false));
        let first_calls = Arc::new(AtomicUsize::new(0));
        let latest_calls = Arc::new(AtomicUsize::new(0));
        let (first_started_tx, first_started_rx) = mpsc::channel();
        let (first_finish_tx, first_finish_rx) = mpsc::channel();
        let (latest_started_tx, latest_started_rx) = mpsc::channel();
        let (latest_finish_tx, latest_finish_rx) = mpsc::channel();
        let first_worker_calls = first_calls.clone();
        assert!(
            updater
                .check_with("owner/launcher", "stable", None, move |_, _, _| {
                    first_worker_calls.fetch_add(1, Ordering::SeqCst);
                    first_started_tx.send(()).unwrap();
                    first_finish_rx.recv().unwrap();
                    Ok(Some(release("v99.0.0")))
                })
                .unwrap()
        );
        first_started_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let first_generation = updater.generation;

        assert!(
            !updater
                .check_with("other/launcher", "nightly", Some("v98.0.0"), |_, _, _| {
                    panic!("a superseded queued request must not start a worker")
                })
                .unwrap()
        );
        let latest_worker_calls = latest_calls.clone();
        assert!(
            !updater
                .check_with(
                    "latest/launcher",
                    "pinned",
                    Some("v100.0.0"),
                    move |repo, track, pinned| {
                        latest_worker_calls.fetch_add(1, Ordering::SeqCst);
                        latest_started_tx.send((repo, track, pinned)).unwrap();
                        latest_finish_rx.recv().unwrap();
                        Ok(Some(release("v100.0.0")))
                    }
                )
                .unwrap()
        );
        assert_eq!(first_calls.load(Ordering::SeqCst), 1);
        assert_eq!(latest_calls.load(Ordering::SeqCst), 0);
        assert_eq!(updater.generation, first_generation);
        assert_eq!(updater.phase(), Phase::Checking);

        first_finish_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let latest_request = loop {
            assert!(
                updater.tick().is_empty(),
                "a superseded result must be ignored"
            );
            if let Ok(request) = latest_started_rx.try_recv() {
                break request;
            }
            assert!(
                Instant::now() < deadline,
                "the latest queued check should start after the first completes"
            );
            thread::yield_now()
        };
        assert_eq!(
            latest_request,
            (
                "latest/launcher".into(),
                "pinned".into(),
                Some("v100.0.0".into())
            )
        );
        assert_eq!(first_calls.load(Ordering::SeqCst), 1);
        assert_eq!(latest_calls.load(Ordering::SeqCst), 1);
        assert_eq!(updater.generation, first_generation + 1);
        assert_eq!(updater.phase(), Phase::Checking);
        assert!(!updater.has_update());

        updater
            .tx
            .send(Completion::Checked {
                generation: first_generation,
                result: Ok(Some(release("v101.0.0"))),
            })
            .unwrap();
        assert!(updater.tick().is_empty());
        assert_eq!(updater.phase(), Phase::Checking);
        assert!(!updater.has_update());

        latest_finish_tx.send(()).unwrap();
        let events = wait_phase(&mut updater, Phase::Available);
        assert_eq!(events, vec![UpdaterEvent::Checked { has_update: true }]);
        assert_eq!(updater.release_tag(), Some("v100.0.0"));
        assert_eq!(first_calls.load(Ordering::SeqCst), 1);
        assert_eq!(latest_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dismiss_is_noop_while_downloading() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let (finish_tx, finish_rx) = mpsc::channel();
        assert!(
            updater
                .prepare_with("owner/launcher", data.path(), move |_, temp| {
                    finish_rx.recv().unwrap();
                    std::fs::write(temp, b"abc").map_err(|e| e.to_string())
                })
                .unwrap()
        );
        let generation = updater.generation;
        let status = updater.status.clone();

        updater.dismiss();

        assert_eq!(updater.phase(), Phase::Downloading);
        assert!(updater.has_update());
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert!(updater.download.is_none());
        assert!(!updater.dismissed);
        assert_eq!(updater.generation, generation);
        assert_eq!(updater.status, status);
        assert!(!updater.can_prepare());
        assert!(!updater.can_restart());
        assert!(updater.tick().is_empty());

        finish_tx.send(()).unwrap();
        wait_phase(&mut updater, Phase::Ready);
        assert!(updater.has_update());
        assert!(updater.can_restart());
    }

    #[test]
    fn dismiss_before_download_clears_the_update() {
        let mut updater = ready_updater();
        assert!(updater.has_update());
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert!(updater.download.is_none());

        updater.dismiss();

        assert!(!updater.has_update());
        assert_eq!(updater.release_tag(), None);
        assert!(updater.download.is_none());
        assert!(!updater.can_prepare());
        assert!(!updater.can_restart());
    }

    #[test]
    fn dismiss_preserves_prepared_and_reboot_required_updates() {
        let (mut updater, _data) = downloaded_updater();
        let download = updater.download.clone();
        let status = updater.status.clone();

        updater.dismiss();

        assert_eq!(updater.phase(), Phase::Ready);
        assert!(updater.has_update());
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.download, download);
        assert_eq!(updater.status, status);
        assert!(!updater.dismissed);
        assert!(updater.can_restart());

        updater
            .restart_with(|_| Ok(3010), || panic!("reboot-required must not relaunch"))
            .unwrap();
        wait_phase(&mut updater, Phase::RestartRequired);
        let status = updater.status.clone();

        updater.dismiss();

        assert_eq!(updater.phase(), Phase::RestartRequired);
        assert!(updater.has_update());
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.download, download);
        assert_eq!(updater.status, status);
        assert!(!updater.dismissed);
        assert!(!updater.can_restart());
    }

    #[test]
    fn check_preserves_a_ready_installer() {
        let (mut updater, _data) = downloaded_updater();
        let download = updater.download.clone();
        let generation = updater.generation;
        let status = updater.status.clone();

        assert!(
            !updater
                .check_with("other/launcher", "nightly", None, |_, _, _| {
                    panic!("checking must not start while an installer is ready")
                })
                .unwrap()
        );
        assert_eq!(updater.phase(), Phase::Ready);
        assert_eq!(updater.download, download);
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.status, status);
        assert_eq!(updater.generation, generation);
        assert!(updater.can_restart());
        assert!(updater.tick().is_empty());
    }

    #[test]
    fn check_preserves_a_reboot_required_installer() {
        let (mut updater, _data) = downloaded_updater();
        updater
            .restart_with(|_| Ok(3010), || panic!("reboot-required must not relaunch"))
            .unwrap();
        wait_phase(&mut updater, Phase::RestartRequired);
        let download = updater.download.clone();
        let generation = updater.generation;
        let status = updater.status.clone();

        assert!(
            !updater
                .check_with("other/launcher", "nightly", None, |_, _, _| {
                    panic!("checking must not start while a reboot is required")
                })
                .unwrap()
        );
        assert_eq!(updater.phase(), Phase::RestartRequired);
        assert_eq!(updater.download, download);
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.status, status);
        assert_eq!(updater.generation, generation);
        assert!(!updater.can_restart());
        assert!(updater.tick().is_empty());
    }

    #[test]
    fn superseded_check_completions_are_ignored() {
        let mut updater = Updater::new(Capabilities::ordinary(false));
        updater
            .check_with("owner/launcher", "stable", None, |_, _, _| {
                Ok(Some(release("v99.0.0")))
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Available);
        let stale_generation = updater.generation;

        let (finish_tx, finish_rx) = mpsc::channel();
        updater
            .check_with("owner/launcher", "stable", None, move |_, _, _| {
                finish_rx.recv().unwrap();
                Ok(Some(release("v100.0.0")))
            })
            .unwrap();
        updater
            .tx
            .send(Completion::Checked {
                generation: stale_generation,
                result: Ok(Some(release("v101.0.0"))),
            })
            .unwrap();
        assert!(updater.tick().is_empty());
        assert_eq!(updater.phase(), Phase::Checking);
        assert!(!updater.has_update());

        finish_tx.send(()).unwrap();
        let events = wait_phase(&mut updater, Phase::Available);
        assert_eq!(events, vec![UpdaterEvent::Checked { has_update: true }]);
        assert_eq!(updater.release_tag(), Some("v100.0.0"));
    }

    #[test]
    fn duplicate_prepares_do_not_start_another_download() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let worker_calls = calls.clone();
        assert!(
            updater
                .prepare_with("owner/launcher", data.path(), move |_, temp| {
                    worker_calls.fetch_add(1, Ordering::SeqCst);
                    started_tx.send(()).unwrap();
                    finish_rx.recv().unwrap();
                    std::fs::write(temp, b"abc").map_err(|e| e.to_string())
                })
                .unwrap()
        );
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let generation = updater.generation;
        assert!(
            !updater
                .prepare_with("other/launcher", data.path(), |_, _| {
                    panic!("a duplicate prepare must not start another download")
                })
                .unwrap()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(updater.generation, generation);
        assert_eq!(updater.phase(), Phase::Downloading);

        finish_tx.send(()).unwrap();
        let events = wait_phase(&mut updater, Phase::Ready);
        assert_eq!(events, vec![UpdaterEvent::Downloaded]);
        assert!(updater.can_restart());
    }

    #[test]
    fn download_failure_can_be_retried_without_losing_the_release() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with("owner/launcher", data.path(), |_, _| {
                Err("network failed".into())
            })
            .unwrap();
        let events = wait_phase(&mut updater, Phase::Failed);
        assert_eq!(
            events,
            vec![UpdaterEvent::Failed {
                message: "network failed".into()
            }]
        );
        assert!(updater.has_update());
        assert!(updater.can_prepare());
        assert!(!updater.can_restart());
    }

    #[test]
    fn install_runs_in_a_worker_and_ui_polls_completion() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with("owner/launcher", data.path(), |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);

        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let relaunches = Arc::new(AtomicUsize::new(0));
        let worker_relaunches = relaunches.clone();
        assert!(
            updater
                .restart_with(
                    move |_| {
                        started_tx.send(()).unwrap();
                        finish_rx.recv().unwrap();
                        Ok(0)
                    },
                    move || {
                        worker_relaunches.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    },
                )
                .unwrap()
        );
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(updater.phase(), Phase::Installing);
        assert!(updater.tick().is_empty());
        assert!(
            !updater
                .restart_with(
                    |_| panic!("duplicate install"),
                    || panic!("duplicate relaunch")
                )
                .unwrap()
        );

        finish_tx.send(()).unwrap();
        let events = wait_phase(&mut updater, Phase::Restarting);
        assert_eq!(
            events,
            vec![UpdaterEvent::Installed {
                reboot_required: false
            }]
        );
        assert_eq!(relaunches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn reboot_required_completion_is_not_a_failure() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with("owner/launcher", data.path(), |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);

        updater
            .restart_with(|_| Ok(3010), || panic!("reboot-required must not relaunch"))
            .unwrap();
        let events = wait_phase(&mut updater, Phase::RestartRequired);
        assert_eq!(
            events,
            vec![UpdaterEvent::Installed {
                reboot_required: true
            }]
        );
        assert!(!updater.can_restart());
        assert!(updater.status.contains("Restart your computer"));
    }

    #[test]
    fn install_failure_keeps_the_download_and_allows_retry() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with("owner/launcher", data.path(), |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);

        updater
            .restart_with(|_| Ok(1603), || panic!("failed install must not relaunch"))
            .unwrap();
        let events = wait_phase(&mut updater, Phase::Failed);
        assert!(matches!(events.as_slice(), [UpdaterEvent::Failed { .. }]));
        assert!(updater.download.is_some());
        assert!(updater.can_restart());
    }
}
