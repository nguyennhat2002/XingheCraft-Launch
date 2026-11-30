use crate::Capabilities;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateIntent {
    Upgrade,
    Rollback,
}

#[derive(Clone, Debug)]
pub(crate) struct SelectedPackage {
    pub(crate) release: Release,
    pub(crate) asset: Asset,
}

#[derive(Clone, Debug)]
struct PreparedPackage {
    selected: SelectedPackage,
    path: PathBuf,
}

fn select_self_update_asset(
    release: &Release,
    repo: &str,
    intent: UpdateIntent,
) -> Result<Asset, String> {
    validate_repo(repo)?;
    let version = model::version(&release.tag)
        .ok_or_else(|| format!("Release {} has an invalid version.", release.tag))?;
    let suffix = match intent {
        UpdateIntent::Upgrade => "",
        UpdateIntent::Rollback => "-rollback",
    };
    let expected_name = format!("xinghe-launcher-windows-x64-{version}{suffix}.msi");
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == expected_name)
        .ok_or_else(|| {
            format!(
                "Release {} is missing the exact {} MSI asset {expected_name} with a valid SHA256 digest.",
                release.tag,
                match intent {
                    UpdateIntent::Upgrade => "Normal",
                    UpdateIntent::Rollback => "Rollback",
                }
            )
        })?;
    validate_asset(asset, repo, &release.tag, &expected_name)?;
    Ok(asset.clone())
}

fn select_update(
    releases: &[Release],
    repo: &str,
    current: &str,
) -> Result<Option<SelectedPackage>, String> {
    validate_repo(repo)?;
    let current = model::version(current)
        .ok_or_else(|| "Running Xinghe Launcher version is invalid.".to_owned())?;
    let mut compatible = false;
    let mut candidates = Vec::new();
    for release in releases {
        let Some(version) = model::version(&release.tag) else {
            continue;
        };
        if let Ok(asset) = select_self_update_asset(release, repo, UpdateIntent::Upgrade) {
            compatible = true;
            if version.cmp_precedence(&current) == std::cmp::Ordering::Greater {
                candidates.push((version, release.clone(), asset));
            }
        }
    }
    candidates.sort_by(|(left, _, _), (right, _, _)| right.cmp_precedence(left));
    if let Some((_, release, asset)) = candidates.into_iter().next() {
        log::info!(target: "updater", "release_selected intent=upgrade tag={}", release.tag);
        return Ok(Some(SelectedPackage { release, asset }));
    }
    if compatible {
        log::info!(target: "updater", "release_selection_empty intent=upgrade");
        Ok(None)
    } else {
        Err(
            "No compatible Xinghe Windows x64 Normal MSI release with a positive size and valid SHA256 digest was found."
                .into(),
        )
    }
}

fn select_previous_stable_rollback(
    releases: &[Release],
    repo: &str,
    current: &str,
) -> Result<SelectedPackage, String> {
    validate_repo(repo)?;
    let current = model::version(current)
        .ok_or_else(|| "Running Xinghe Launcher version is invalid.".to_owned())?;
    let previous = releases
        .iter()
        .filter_map(|release| model::version(&release.tag).map(|version| (release, version)))
        .filter(|(release, version)| {
            !release.prerelease
                && version.pre.is_empty()
                && version.cmp_precedence(&current) == std::cmp::Ordering::Less
        })
        .max_by(|(_, left), (_, right)| left.cmp_precedence(right))
        .map(|(release, _)| release)
        .ok_or_else(|| "No previous stable Xinghe Launcher release is available.".to_owned())?;
    let asset = select_self_update_asset(previous, repo, UpdateIntent::Rollback)
        .map_err(|error| format!("Rollback release {} is unavailable: {error}", previous.tag))?;
    log::info!(target: "updater", "release_selected intent=rollback tag={}", previous.tag);
    Ok(SelectedPackage {
        release: previous.clone(),
        asset,
    })
}

fn relaunch_after_install(
    relaunch: impl FnOnce() -> Result<(), String>,
) -> Result<MsiExit, InstallFailure> {
    log::info!(target: "updater", "relaunch_started");
    relaunch().map_err(|error| {
        log::warn!(target: "updater", "relaunch_failed error={error}");
        InstallFailure::Relaunch(format!(
            "Update installed but Xinghe Launcher could not restart: {error}"
        ))
    })?;
    log::info!(target: "updater", "relaunch_succeeded");
    Ok(MsiExit::Success)
}

fn run_install_with(
    path: &std::path::Path,
    install: impl FnOnce(&std::path::Path) -> Result<i32, String>,
    relaunch: impl FnOnce() -> Result<(), String>,
) -> Result<MsiExit, InstallFailure> {
    log::info!(target: "updater", "install_started");
    let code = install(path).map_err(|error| {
        log::error!(target: "updater", "installer_start_failed error={error}");
        InstallFailure::Installer(error)
    })?;
    let outcome = classify_msi_exit(code);
    log::info!(target: "updater", "msi_exit code={code} classification={outcome:?}");
    match outcome {
        MsiExit::Success => relaunch_after_install(relaunch),
        MsiExit::RebootRequired => Ok(outcome),
        MsiExit::Failure(code) => Err(InstallFailure::Installer(format!(
            "Xinghe Launcher installer exited with {code}."
        ))),
    }
}

#[derive(Debug)]
enum InstallFailure {
    Verification(String),
    Installer(String),
    Relaunch(String),
}

fn run_install_with_verified(
    path: &Path,
    asset: &Asset,
    install: impl FnOnce(&Path) -> Result<i32, String>,
    relaunch: impl FnOnce() -> Result<(), String>,
) -> Result<MsiExit, InstallFailure> {
    // Keep the verified file open without write/delete sharing until the installer
    // process exits, so its pathname cannot be swapped before msiexec opens it.
    let _installer = open_verified_installer(path, asset)
        .inspect(|_| {
            log::info!(target: "updater", "installer_verified source=preinstall");
        })
        .map_err(|error| {
            log::warn!(target: "updater", "installer_verify_failed source=preinstall error={error}");
            InstallFailure::Verification(error)
        })?;
    run_install_with(path, install, relaunch)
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

fn verify_installer_with(
    path: &Path,
    asset: &Asset,
    open: impl FnOnce(&Path) -> Result<File, String>,
) -> Result<File, String> {
    if asset.size == 0 {
        return Err("Installer metadata must include a positive size.".into());
    }
    let expected = require_sha256(asset)?;
    let mut file = open(path)?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Cached installer is not a regular file.".into());
    }
    if metadata.len() != asset.size {
        return Err(format!(
            "Installer size mismatch: expected {}, got {}.",
            asset.size,
            metadata.len()
        ));
    }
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
    Ok(file)
}

fn verify_installer(path: &Path, asset: &Asset) -> Result<(), String> {
    verify_installer_with(path, asset, |path| {
        File::open(path).map_err(|e| e.to_string())
    })
    .map(|_| ())
}

#[cfg(windows)]
fn open_installer_for_install(path: &Path) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn open_installer_for_install(path: &Path) -> Result<File, String> {
    File::open(path).map_err(|e| e.to_string())
}

fn open_verified_installer(path: &Path, asset: &Asset) -> Result<File, String> {
    verify_installer_with(path, asset, open_installer_for_install)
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
            Ok(()) => {
                log::info!(target: "updater", "installer_verified source=cache");
                return Ok(cached);
            }
            Err(error) => {
                log::warn!(target: "updater", "installer_cache_invalid error={error}");
                std::fs::remove_file(&cached).map_err(|e| e.to_string())?;
            }
        }
    }

    let temp = tempfile::Builder::new()
        .prefix(".xinghe-update-")
        .suffix(".msi.tmp")
        .tempfile_in(&updates)
        .map_err(|e| e.to_string())?;
    log::info!(target: "updater", "installer_download_started");
    download(asset, temp.path())?;
    log::info!(target: "updater", "installer_download_finished");
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    verify_installer(temp.path(), asset)?;
    log::info!(target: "updater", "installer_verified source=download");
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

#[derive(Clone, Debug)]
struct FetchedCandidates {
    updates: Vec<Release>,
    stable: Vec<Release>,
}

enum Completion {
    Checked {
        generation: u64,
        repo: String,
        result: Result<FetchedCandidates, String>,
    },
    Downloaded {
        generation: u64,
        result: Result<PreparedPackage, String>,
    },
    Installed {
        generation: u64,
        result: Result<MsiExit, InstallFailure>,
    },
}

type CheckFetch =
    dyn FnOnce(String, String, Option<String>) -> Result<FetchedCandidates, String> + Send;

struct CheckRequest {
    repo: String,
    track: String,
    pinned: Option<String>,
    fetch: Box<CheckFetch>,
}

fn repo_parts(repo: &str) -> Result<(&str, &str), String> {
    let Some((owner, name)) = repo.split_once('/') else {
        return Err("Enter a valid owner/repository.".into());
    };
    if owner.is_empty()
        || name.is_empty()
        || matches!(owner, "." | "..")
        || matches!(name, "." | "..")
        || name.contains('/')
        || owner
            .bytes()
            .chain(name.bytes())
            .any(|b| !(b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
    {
        return Err("Repository must be an owner/repository pair.".into());
    }
    Ok((owner, name))
}

fn validate_repo(repo: &str) -> Result<&str, String> {
    repo_parts(repo)?;
    Ok(repo)
}

fn validate_github_url(raw: &str, repo: &str, suffix: &[&str]) -> Result<(), String> {
    let (owner, name) = repo_parts(repo)?;
    let mut path = Vec::with_capacity(suffix.len() + 2);
    path.extend([owner, name]);
    path.extend_from_slice(suffix);
    let mut expected = reqwest::Url::parse("https://github.com").map_err(|e| e.to_string())?;
    expected
        .path_segments_mut()
        .map_err(|_| "GitHub URL must support path segments.".to_owned())?
        .extend(path);
    let url = reqwest::Url::parse(raw).map_err(|e| e.to_string())?;
    if url != expected || raw != expected.as_str() {
        return Err(
            "GitHub URL must be a canonical HTTPS github.com URL for the configured repository."
                .into(),
        );
    }
    Ok(())
}

fn validate_asset(asset: &Asset, repo: &str, tag: &str, expected_name: &str) -> Result<(), String> {
    if asset.size == 0 {
        return Err("Installer metadata must include a positive size.".into());
    }
    require_sha256(asset)?;
    if asset
        .url
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err("Release asset does not match the configured Xinghe repository.".into());
    }
    let prefix = format!("https://github.com/{repo}/releases/download/");
    let url = reqwest::Url::parse(&asset.url).map_err(|e| e.to_string())?;
    let segments: Vec<_> = url.path_segments().map_or(Vec::new(), |s| s.collect());
    let Some((owner, name)) = repo.split_once('/') else {
        return Err("Repository must be an owner/repository pair.".into());
    };
    if !asset.url.starts_with(&prefix)
        || asset
            .url
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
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
        || segments[0] != owner
        || segments[1] != name
        || segments[2] != "releases"
        || segments[3] != "download"
        || segments[4] != tag
        || segments[5] != expected_name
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

const RELEASES_PER_PAGE: u32 = 100;
const MAX_RELEASE_PAGES: u32 = 100;
const NO_PINNED_RELEASE: &str = "No Xinghe release tag is pinned";

fn release_page_url(repo: &str, page: u32) -> Result<reqwest::Url, String> {
    validate_repo(repo)?;
    let mut url = reqwest::Url::parse(&format!("https://api.github.com/repos/{repo}/releases"))
        .map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("per_page", &RELEASES_PER_PAGE.to_string())
        .append_pair("page", &page.to_string());
    Ok(url)
}

fn collect_pages<T>(
    mut fetch_page: impl FnMut(u32) -> Result<Vec<T>, String>,
) -> Result<Vec<T>, String> {
    let mut items = Vec::new();
    let mut page = 1;
    loop {
        let mut batch = fetch_page(page)?;
        if batch.is_empty() {
            return Ok(items);
        }
        items.append(&mut batch);
        if page >= MAX_RELEASE_PAGES {
            return Err(format!(
                "GitHub release pagination limit ({MAX_RELEASE_PAGES} pages) exceeded."
            ));
        }
        page = page
            .checked_add(1)
            .ok_or("GitHub release page number exhausted.")?;
    }
}

fn optional_json_string(value: &serde_json::Value, key: &str) -> Result<String, String> {
    match value.get(key) {
        None | Some(serde_json::Value::Null) => Ok(String::new()),
        Some(serde_json::Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!(
            "Malformed GitHub release: {key} must be a string or null."
        )),
    }
}

fn parse_release(value: &serde_json::Value, repo: &str) -> Result<Option<Release>, String> {
    let draft = value
        .get("draft")
        .and_then(serde_json::Value::as_bool)
        .ok_or("Malformed GitHub release: draft must be a boolean.")?;
    if draft {
        return Ok(None);
    }
    let prerelease = value
        .get("prerelease")
        .and_then(serde_json::Value::as_bool)
        .ok_or("Malformed GitHub release: prerelease must be a boolean.")?;
    let tag = value
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .filter(|tag| !tag.is_empty())
        .ok_or("Malformed GitHub release: tag_name must be a non-empty string.")?
        .to_owned();
    let asset_values = value
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or("Malformed GitHub release: assets must be an array.")?;
    let mut assets = Vec::with_capacity(asset_values.len());
    for (index, asset) in asset_values.iter().enumerate() {
        let name = asset
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                format!("Malformed GitHub asset {index}: name must be a non-empty string.")
            })?
            .to_owned();
        let url = asset
            .get("browser_download_url")
            .and_then(serde_json::Value::as_str)
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                format!(
                    "Malformed GitHub asset {index}: browser_download_url must be a non-empty string."
                )
            })?
            .to_owned();
        validate_github_url(&url, repo, &["releases", "download", &tag, &name]).map_err(
            |error| {
                format!("Malformed GitHub asset {index}: invalid browser_download_url: {error}")
            },
        )?;
        let size = asset
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                format!("Malformed GitHub asset {index}: size must be an unsigned integer.")
            })?;
        let sha256 = match asset.get("digest") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(digest)) => Some(
                digest
                    .strip_prefix("sha256:")
                    .filter(|digest| valid_sha256(digest))
                    .ok_or_else(|| {
                        format!("Malformed GitHub asset {index}: invalid SHA256 digest.")
                    })?
                    .to_owned(),
            ),
            Some(_) => {
                return Err(format!(
                    "Malformed GitHub asset {index}: digest must be a string or null."
                ));
            }
        };
        assets.push(Asset {
            name,
            url,
            size,
            sha256,
        });
    }
    let url = match value.get("html_url") {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(url)) => {
            validate_github_url(url, repo, &["releases", "tag", &tag])
                .map_err(|error| format!("Malformed GitHub release: invalid html_url: {error}"))?;
            url.clone()
        }
        Some(_) => {
            return Err("Malformed GitHub release: html_url must be a string or null.".into());
        }
    };
    Ok(Some(Release {
        tag,
        notes: optional_json_string(value, "body")?,
        published_at: optional_json_string(value, "published_at")?,
        url,
        prerelease,
        assets,
    }))
}

fn parse_release_page(value: &serde_json::Value, repo: &str) -> Result<Vec<Release>, String> {
    let values = value
        .as_array()
        .ok_or("Malformed GitHub releases response: expected an array.")?;
    let mut releases = Vec::new();
    for value in values {
        if let Some(release) = parse_release(value, repo)? {
            releases.push(release);
        }
    }
    Ok(releases)
}

fn release_is_prerelease(release: &Release) -> bool {
    release.prerelease
        || model::version(&release.tag).is_some_and(|version| !version.pre.is_empty())
}

fn project_candidates(
    releases: Vec<Release>,
    track: &str,
    pinned: Option<&str>,
) -> Result<FetchedCandidates, String> {
    let pinned = match track {
        "pinned" => Some(
            pinned
                .filter(|tag| !tag.is_empty())
                .ok_or(NO_PINNED_RELEASE)?,
        ),
        _ => None,
    };
    let mut updates = Vec::new();
    let mut stable = Vec::new();
    for release in releases {
        let prerelease = release_is_prerelease(&release);
        if !prerelease {
            stable.push(release.clone());
        }
        let include = match (track, pinned) {
            ("pinned", Some(tag)) => release.tag == tag,
            ("nightly", _) => prerelease,
            _ => !prerelease,
        };
        if include {
            updates.push(release);
        }
    }
    Ok(FetchedCandidates { updates, stable })
}

fn fetch_candidates(
    repo: String,
    track: String,
    pinned: Option<String>,
) -> Result<FetchedCandidates, String> {
    validate_repo(&repo)?;
    if track == "pinned" && pinned.as_deref().unwrap_or_default().is_empty() {
        return Err(NO_PINNED_RELEASE.into());
    }
    let client = update_client()?;
    let values = collect_pages(|page| {
        let url = release_page_url(&repo, page)?;
        client
            .get(url)
            .send()
            .and_then(|response| response.error_for_status())
            .and_then(|response| response.json::<Vec<serde_json::Value>>())
            .map_err(|e| e.to_string())
    })?;
    let releases = parse_release_page(&serde_json::Value::Array(values), &repo)?;
    project_candidates(releases, &track, pinned.as_deref())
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
    update_candidate: Option<SelectedPackage>,
    rollback_candidate: Option<SelectedPackage>,
    rollback_checking: bool,
    intent: Option<UpdateIntent>,
    intent_package: Option<SelectedPackage>,
    prepared: Option<PreparedPackage>,
    msi_installed: bool,
    transfer: Option<Arc<backend::TransferControl>>,
    pub status: String,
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
            update_candidate: None,
            rollback_candidate: None,
            rollback_checking: false,
            intent: None,
            intent_package: None,
            prepared: None,
            msi_installed: false,
            transfer: None,
            status: String::new(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn has_update(&self) -> bool {
        self.update_candidate.is_some()
    }

    pub fn release_tag(&self) -> Option<&str> {
        self.update_candidate
            .as_ref()
            .map(|selected| selected.release.tag.as_str())
    }

    pub fn rollback_tag(&self) -> Option<&str> {
        self.rollback_candidate
            .as_ref()
            .map(|selected| selected.release.tag.as_str())
    }

    pub fn intent(&self) -> Option<UpdateIntent> {
        self.intent
    }

    fn intent_selected(&self) -> Option<&SelectedPackage> {
        self.prepared
            .as_ref()
            .map(|prepared| &prepared.selected)
            .or(self.intent_package.as_ref())
    }

    pub fn intent_tag(&self) -> Option<&str> {
        self.intent_selected()
            .map(|selected| selected.release.tag.as_str())
    }

    pub fn intent_asset_name(&self) -> Option<&str> {
        self.intent_selected()
            .map(|selected| selected.asset.name.as_str())
    }

    pub fn verified_download_path(&self) -> Option<&Path> {
        self.prepared
            .as_ref()
            .map(|prepared| prepared.path.as_path())
    }

    pub fn is_checking_rollback(&self) -> bool {
        self.rollback_checking
    }

    pub fn is_busy(&self) -> bool {
        self.active.is_some() || self.prepared.is_some()
    }

    pub fn has_active_worker(&self) -> bool {
        self.active.is_some()
    }

    pub fn can_prepare(&self, intent: UpdateIntent) -> bool {
        !self.is_busy()
            && !self.is_checking_rollback()
            && !matches!(
                self.phase,
                Phase::Checking
                    | Phase::Downloading
                    | Phase::Installing
                    | Phase::Ready
                    | Phase::Restarting
                    | Phase::RestartRequired
            )
            && match intent {
                UpdateIntent::Upgrade => self.update_candidate.is_some(),
                UpdateIntent::Rollback => self.rollback_candidate.is_some(),
            }
    }

    pub fn can_restart(&self) -> bool {
        self.verified_download_path().is_some()
            && self.active.is_none()
            && !matches!(self.phase, Phase::RestartRequired | Phase::Restarting)
    }

    pub fn dismiss(&mut self) {
        if self.update_candidate.is_none() || self.is_busy() {
            return;
        }
        self.update_candidate = None;
    }

    pub fn cancel_download(&mut self) {
        if let Some(control) = &self.transfer {
            control
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_candidates(
        &mut self,
        update: Option<SelectedPackage>,
        rollback: Option<SelectedPackage>,
    ) {
        debug_assert!(
            self.active.is_none() && self.queued_check.is_none() && self.prepared.is_none(),
            "test candidates must be injected while the updater is idle"
        );
        self.update_candidate = update;
        self.rollback_candidate = rollback;
        self.rollback_checking = false;
        self.intent = None;
        self.intent_package = None;
        self.msi_installed = false;
        self.transfer = None;
        self.phase = Phase::Idle;
        self.status.clear();
    }

    fn next_generation(&mut self) -> Result<u64, String> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or("Updater generation exhausted.")?;
        Ok(self.generation)
    }

    fn failed(&mut self, message: String) -> UpdaterEvent {
        log::warn!(target: "updater", "operation_failed error={message}");
        self.phase = Phase::Failed;
        self.rollback_checking = false;
        self.status = message.clone();
        UpdaterEvent::Failed { message }
    }

    pub fn check(&mut self, repo: &str, track: &str, pinned: Option<&str>) -> Result<bool, String> {
        self.check_with(repo, track, pinned, fetch_candidates)
    }

    fn check_with(
        &mut self,
        repo: &str,
        track: &str,
        pinned: Option<&str>,
        fetch: impl FnOnce(String, String, Option<String>) -> Result<FetchedCandidates, String>
        + Send
        + 'static,
    ) -> Result<bool, String> {
        self.capabilities.require_network()?;
        if self.prepared.is_some() || matches!(self.phase, Phase::Ready | Phase::RestartRequired) {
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
        if self.is_busy() {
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
                log::error!(target: "updater", "check_rejected error={error}");
                self.phase = Phase::Failed;
                self.status = error.clone();
                self.update_candidate = None;
                self.rollback_candidate = None;
                self.rollback_checking = false;
                self.intent = None;
                self.intent_package = None;
                self.prepared = None;
                self.msi_installed = false;
                self.transfer = None;
                return Err(error);
            }
        }
        let generation = self.next_generation()?;
        self.active = Some(Worker::Check(generation));
        self.phase = Phase::Checking;
        self.update_candidate = None;
        self.rollback_candidate = None;
        self.rollback_checking = true;
        self.intent = None;
        self.intent_package = None;
        self.prepared = None;
        self.msi_installed = false;
        self.transfer = None;
        self.status = "Checking Xinghe Launcher releases…".into();
        log::info!(target: "updater", "check_started track={track} pinned={}", pinned.is_some());
        let tx = self.tx.clone();
        let completion_repo = repo.clone();
        thread::spawn(move || {
            let _ = tx.send(Completion::Checked {
                generation,
                repo: completion_repo,
                result: fetch(repo, track, pinned),
            });
        });
        Ok(())
    }

    pub fn prepare(
        &mut self,
        repo: &str,
        data: &Path,
        intent: UpdateIntent,
    ) -> Result<bool, String> {
        let control = Arc::new(backend::TransferControl::default());
        let worker_control = Arc::clone(&control);
        self.prepare_with_control(repo, data, intent, control, move |asset, temp| {
            backend::download_asset(asset, temp, &worker_control, |_, _| {})
        })
    }

    #[cfg(test)]
    fn prepare_with(
        &mut self,
        repo: &str,
        data: &Path,
        intent: UpdateIntent,
        download: impl FnOnce(&Asset, &Path) -> Result<(), String> + Send + 'static,
    ) -> Result<bool, String> {
        self.prepare_with_control(
            repo,
            data,
            intent,
            Arc::new(backend::TransferControl::default()),
            download,
        )
    }

    fn prepare_with_control(
        &mut self,
        repo: &str,
        data: &Path,
        intent: UpdateIntent,
        control: Arc<backend::TransferControl>,
        download: impl FnOnce(&Asset, &Path) -> Result<(), String> + Send + 'static,
    ) -> Result<bool, String> {
        self.capabilities.require_network()?;
        self.capabilities.require_persistence()?;
        if !self.can_prepare(intent) {
            return Ok(false);
        }
        let release = match intent {
            UpdateIntent::Upgrade => self
                .update_candidate
                .as_ref()
                .map(|selected| selected.release.clone())
                .ok_or("No Xinghe Launcher update is available.")?,
            UpdateIntent::Rollback => self
                .rollback_candidate
                .as_ref()
                .map(|selected| selected.release.clone())
                .ok_or("No Xinghe Launcher rollback is available.")?,
        };
        let asset = select_self_update_asset(&release, repo, intent)?;
        let selected = SelectedPackage { release, asset };
        let identity = CacheIdentity::new(repo, &selected.release, &selected.asset);
        let data = data.to_path_buf();
        let generation = self.next_generation()?;
        self.active = Some(Worker::Download(generation));
        self.phase = Phase::Downloading;
        self.intent = Some(intent);
        self.intent_package = Some(selected.clone());
        self.msi_installed = false;
        self.transfer = Some(Arc::clone(&control));
        self.status = match intent {
            UpdateIntent::Upgrade => "Downloading Xinghe Launcher update…".into(),
            UpdateIntent::Rollback => format!(
                "Downloading Xinghe Launcher rollback {}…",
                self.rollback_tag().unwrap_or_default()
            ),
        };
        log::info!(
            target: "updater",
            "download_started intent={intent:?} tag={}",
            selected.release.tag
        );
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result =
                obtain_cached_installer(&identity, &selected.asset, &data, |asset, temp| {
                    if control.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                        return Err("Download cancelled.".into());
                    }
                    download(asset, temp)
                })
                .and_then(|path| {
                    if control.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                        Err("Download cancelled.".into())
                    } else {
                        Ok(PreparedPackage { selected, path })
                    }
                });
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
        if self.active.is_some() || matches!(self.phase, Phase::Restarting | Phase::RestartRequired)
        {
            return Ok(false);
        }
        let prepared = self.prepared.clone().ok_or_else(|| {
            self.intent_asset_name().map_or_else(
                || "The update download is not ready yet.".to_owned(),
                |asset| format!("The verified download for {asset} is not ready yet."),
            )
        })?;
        let generation = self.next_generation()?;
        let relaunch_only = self.msi_installed;
        self.cancel_download();
        self.active = Some(Worker::Install(generation));
        self.phase = Phase::Installing;
        self.status = if relaunch_only {
            "Restarting Xinghe Launcher…".into()
        } else {
            match (self.intent(), self.intent_tag()) {
                (Some(UpdateIntent::Rollback), Some(tag)) => {
                    format!("Installing Xinghe Launcher rollback {tag}…")
                }
                (Some(UpdateIntent::Rollback), None) => {
                    "Installing Xinghe Launcher rollback…".into()
                }
                _ => "Installing Xinghe Launcher update…".into(),
            }
        };
        log::info!(target: "updater", "install_requested relaunch_only={relaunch_only}");
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = if relaunch_only {
                relaunch_after_install(relaunch)
            } else {
                run_install_with_verified(
                    &prepared.path,
                    &prepared.selected.asset,
                    install,
                    relaunch,
                )
            };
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
            Completion::Checked { repo, result, .. } => {
                self.rollback_checking = false;
                let result = result.and_then(|candidates| {
                    let update =
                        select_update(&candidates.updates, &repo, env!("CARGO_PKG_VERSION"))?;
                    let rollback = select_previous_stable_rollback(
                        &candidates.stable,
                        &repo,
                        env!("CARGO_PKG_VERSION"),
                    )
                    .ok();
                    Ok((update, rollback))
                });
                match result {
                    Ok((update, rollback)) => {
                        let has_update = update.is_some();
                        log::info!(target: "updater", "check_finished has_update={has_update}");
                        self.update_candidate = update;
                        self.rollback_candidate = rollback;
                        self.intent = None;
                        self.intent_package = None;
                        if self.update_candidate.is_some() {
                            self.phase = Phase::Available;
                            self.status = format!(
                                "Xinghe Launcher {} is available.",
                                self.release_tag().unwrap_or_default()
                            );
                            Some(UpdaterEvent::Checked { has_update: true })
                        } else {
                            self.phase = Phase::Idle;
                            self.status = format!(
                                "Xinghe Launcher {} is up to date.",
                                env!("CARGO_PKG_VERSION")
                            );
                            Some(UpdaterEvent::Checked { has_update: false })
                        }
                    }
                    Err(error) => {
                        self.update_candidate = None;
                        self.rollback_candidate = None;
                        Some(self.failed(error))
                    }
                }
            }
            Completion::Downloaded { result, .. } => {
                let cancelled = self.transfer.as_ref().is_some_and(|control| {
                    control.cancelled.load(std::sync::atomic::Ordering::Relaxed)
                });
                self.transfer = None;
                if cancelled {
                    return Some(self.failed("Download cancelled.".into()));
                }
                match result {
                    Ok(prepared) => {
                        log::info!(
                            target: "updater",
                            "download_finished intent={:?} tag={}",
                            self.intent(),
                            self.intent_tag().unwrap_or("None")
                        );
                        self.prepared = Some(prepared);
                        self.phase = Phase::Ready;
                        self.status = match self.intent {
                            Some(UpdateIntent::Rollback) => {
                                "Rollback downloaded. Restart to install it.".into()
                            }
                            _ => "Update downloaded. Restart to install it.".into(),
                        };
                        Some(UpdaterEvent::Downloaded)
                    }
                    Err(error) => Some(self.failed(error)),
                }
            }
            Completion::Installed { result, .. } => match result {
                Ok(MsiExit::Success) => {
                    log::info!(target: "updater", "install_finished reboot_required=false");
                    self.msi_installed = true;
                    self.phase = Phase::Restarting;
                    self.status = match self.intent {
                        Some(UpdateIntent::Rollback) => {
                            "Rollback installed. Restarting Xinghe Launcher…".into()
                        }
                        _ => "Update installed. Restarting Xinghe Launcher…".into(),
                    };
                    Some(UpdaterEvent::Installed {
                        reboot_required: false,
                    })
                }
                Ok(MsiExit::RebootRequired) => {
                    log::info!(target: "updater", "install_finished reboot_required=true");
                    self.msi_installed = true;
                    self.phase = Phase::RestartRequired;
                    self.status = match self.intent {
                        Some(UpdateIntent::Rollback) => {
                            "Rollback installed. Restart your computer to finish the rollback."
                                .into()
                        }
                        _ => "Update installed. Restart your computer to finish the update.".into(),
                    };
                    Some(UpdaterEvent::Installed {
                        reboot_required: true,
                    })
                }
                Err(InstallFailure::Verification(error)) => {
                    self.prepared = None;
                    self.msi_installed = false;
                    Some(self.failed(error))
                }
                Err(InstallFailure::Installer(error)) => Some(self.failed(error)),
                Err(InstallFailure::Relaunch(error)) => {
                    self.msi_installed = true;
                    Some(self.failed(error))
                }
                Ok(MsiExit::Failure(code)) => {
                    self.msi_installed = false;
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
            atomic::{AtomicBool, AtomicUsize, Ordering},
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
                Ok(fetched(vec![release("v99.0.0")]))
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Available);
        updater
    }

    fn downloaded_updater() -> (Updater, tempfile::TempDir) {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with(
                "owner/launcher",
                data.path(),
                UpdateIntent::Upgrade,
                |_, temp| std::fs::write(temp, b"abc").map_err(|e| e.to_string()),
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);
        (updater, data)
    }

    const REPO: &str = "owner/launcher";
    const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn asset_at(tag: &str, name: &str) -> Asset {
        Asset {
            name: name.into(),
            url: format!("https://github.com/{REPO}/releases/download/{tag}/{name}"),
            size: 3,
            sha256: Some(SHA256.into()),
        }
    }

    fn asset(name: &str) -> Asset {
        asset_at("v0.13.8", name)
    }

    fn release_with_assets(tag: &str, assets: Vec<Asset>) -> Release {
        Release {
            tag: tag.into(),
            notes: String::new(),
            published_at: String::new(),
            url: String::new(),
            prerelease: false,
            assets,
        }
    }

    fn normal_asset_name(tag: &str) -> String {
        let version = tag.strip_prefix('v').unwrap_or(tag);
        format!("xinghe-launcher-windows-x64-{version}.msi")
    }

    fn rollback_asset(tag: &str) -> Asset {
        let version = tag.strip_prefix('v').unwrap_or(tag);
        asset_at(
            tag,
            &format!("xinghe-launcher-windows-x64-{version}-rollback.msi"),
        )
    }

    fn rollback_release(tag: &str) -> Release {
        release_with_assets(tag, vec![rollback_asset(tag)])
    }

    fn release(tag: &str) -> Release {
        release_with_assets(tag, vec![asset_at(tag, &normal_asset_name(tag))])
    }

    fn release_in_repo(repo: &str, tag: &str) -> Release {
        let mut release = release(tag);
        let name = release.assets[0].name.clone();
        release.assets[0].url = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
        release
    }

    fn api_release(tag: &str, draft: bool, prerelease: bool) -> serde_json::Value {
        let name = normal_asset_name(tag);
        serde_json::json!({
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "body": "notes",
            "published_at": "2026-11-30T00:00:00Z",
            "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
            "assets": [{
                "name": name,
                "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/{name}"),
                "size": 3,
                "digest": format!("sha256:{SHA256}")
            }]
        })
    }

    fn release_tags(releases: &[Release]) -> Vec<&str> {
        releases
            .iter()
            .map(|release| release.tag.as_str())
            .collect()
    }

    fn fetched(updates: Vec<Release>) -> FetchedCandidates {
        FetchedCandidates {
            updates,
            stable: Vec::new(),
        }
    }

    fn idle_updater() -> Updater {
        Updater::new(Capabilities::ordinary(false))
    }

    fn test_updater() -> Updater {
        let mut updater = idle_updater();
        updater.generation = 1;
        updater.active = Some(Worker::Check(1));
        updater.phase = Phase::Checking;
        updater.rollback_checking = true;
        updater
    }

    fn selected_package(release: Release, intent: UpdateIntent) -> SelectedPackage {
        let asset = select_self_update_asset(&release, REPO, intent).unwrap();
        SelectedPackage { release, asset }
    }

    fn update_package(tag: &str) -> SelectedPackage {
        selected_package(release(tag), UpdateIntent::Upgrade)
    }

    fn rollback_package(tag: &str) -> SelectedPackage {
        selected_package(rollback_release(tag), UpdateIntent::Rollback)
    }

    fn checked_completion_with(update: SelectedPackage, rollback: SelectedPackage) -> Completion {
        Completion::Checked {
            generation: 1,
            repo: REPO.into(),
            result: Ok(FetchedCandidates {
                updates: vec![update.release.clone()],
                stable: vec![update.release, rollback.release],
            }),
        }
    }

    #[test]
    fn normal_and_rollback_candidates_coexist_without_cross_selection() {
        let mut updater = test_updater();
        updater.apply(checked_completion_with(
            update_package("v99.0.0"),
            rollback_package("v0.13.6"),
        ));

        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.rollback_tag(), Some("v0.13.6"));
        assert!(updater.can_prepare(UpdateIntent::Upgrade));
        assert!(updater.can_prepare(UpdateIntent::Rollback));
        assert_eq!(updater.intent(), None);
        assert!(!updater.is_checking_rollback());
        assert!(!updater.is_busy());
    }

    #[test]
    fn prepared_rollback_blocks_normal_prepare_and_dismiss() {
        let mut updater = test_updater();
        updater.apply(checked_completion_with(
            update_package("v99.0.0"),
            rollback_package("v0.13.6"),
        ));
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Rollback, |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);

        assert_eq!(updater.intent(), Some(UpdateIntent::Rollback));
        assert_eq!(updater.intent_tag(), Some("v0.13.6"));
        assert_eq!(
            updater.intent_asset_name(),
            Some("xinghe-launcher-windows-x64-0.13.6-rollback.msi")
        );
        assert!(updater.verified_download_path().is_some());
        assert!(updater.is_busy());
        assert!(!updater.can_prepare(UpdateIntent::Upgrade));
        assert!(!updater.can_prepare(UpdateIntent::Rollback));
        updater.dismiss();
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.rollback_tag(), Some("v0.13.6"));
        assert!(updater.verified_download_path().is_some());
    }

    #[test]
    fn normal_dismissal_preserves_an_independent_rollback_candidate() {
        let mut updater = test_updater();
        updater.apply(checked_completion_with(
            update_package("v99.0.0"),
            rollback_package("v0.13.6"),
        ));

        updater.dismiss();

        assert!(!updater.has_update());
        assert_eq!(updater.release_tag(), None);
        assert_eq!(updater.rollback_tag(), Some("v0.13.6"));
        assert!(!updater.can_prepare(UpdateIntent::Upgrade));
        assert!(updater.can_prepare(UpdateIntent::Rollback));
    }

    #[test]
    fn rollback_search_blocks_prepare_and_never_falls_back_to_n2() {
        let mut updater = idle_updater();
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        updater
            .check_with(REPO, "stable", None, move |_, _, _| {
                started_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                Ok(FetchedCandidates {
                    updates: vec![release("v99.0.0")],
                    stable: vec![release("v0.13.6"), rollback_release("v0.13.5")],
                })
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();

        assert!(updater.is_checking_rollback());
        assert!(updater.is_busy());
        assert!(!updater.can_prepare(UpdateIntent::Upgrade));
        assert!(!updater.can_prepare(UpdateIntent::Rollback));
        assert!(
            !updater
                .prepare_with(REPO, data.path(), UpdateIntent::Rollback, |_, _| {
                    panic!("prepare must not overlap a rollback search")
                })
                .unwrap()
        );

        finish_tx.send(()).unwrap();
        wait_phase(&mut updater, Phase::Available);
        assert!(!updater.is_checking_rollback());
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.rollback_tag(), None);
        assert!(updater.can_prepare(UpdateIntent::Upgrade));
        assert!(!updater.can_prepare(UpdateIntent::Rollback));
    }

    #[test]
    fn queued_check_preserves_independent_rollback_selection() {
        let mut updater = idle_updater();
        let (first_started_tx, first_started_rx) = mpsc::channel();
        let (first_finish_tx, first_finish_rx) = mpsc::channel();
        let (latest_started_tx, latest_started_rx) = mpsc::channel();
        let (latest_finish_tx, latest_finish_rx) = mpsc::channel();
        updater
            .check_with(REPO, "stable", None, move |_, _, _| {
                first_started_tx.send(()).unwrap();
                first_finish_rx.recv().unwrap();
                Ok(fetched(vec![release("v99.0.0")]))
            })
            .unwrap();
        first_started_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        updater
            .check_with(REPO, "stable", None, move |_, _, _| {
                latest_started_tx.send(()).unwrap();
                latest_finish_rx.recv().unwrap();
                Ok(FetchedCandidates {
                    updates: vec![release("v100.0.0")],
                    stable: vec![rollback_release("v0.13.6")],
                })
            })
            .unwrap();

        first_finish_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while latest_started_rx.try_recv().is_err() {
            assert!(updater.tick().is_empty());
            assert!(Instant::now() < deadline, "queued check did not start");
            thread::yield_now();
        }
        assert_eq!(updater.phase(), Phase::Checking);
        assert!(updater.is_checking_rollback());

        latest_finish_tx.send(()).unwrap();
        wait_phase(&mut updater, Phase::Available);
        assert_eq!(updater.release_tag(), Some("v100.0.0"));
        assert_eq!(updater.rollback_tag(), Some("v0.13.6"));
        assert!(!updater.is_checking_rollback());
    }

    #[test]
    fn rollback_download_freezes_the_selected_package_and_intent() {
        let mut updater = idle_updater();
        updater.set_test_candidates(
            Some(update_package("v99.0.0")),
            Some(rollback_package("v0.13.6")),
        );
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        updater
            .prepare_with(
                REPO,
                data.path(),
                UpdateIntent::Rollback,
                move |asset, temp| {
                    started_tx.send(asset.clone()).unwrap();
                    finish_rx.recv().unwrap();
                    std::fs::write(temp, b"abc").map_err(|e| e.to_string())
                },
            )
            .unwrap();
        let downloaded_asset = started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        updater.rollback_candidate.as_mut().unwrap().release.tag = "mutated".into();
        updater.rollback_candidate.as_mut().unwrap().asset.name = "mutated.msi".into();

        assert_eq!(updater.intent(), Some(UpdateIntent::Rollback));
        assert_eq!(updater.intent_tag(), Some("v0.13.6"));
        assert_eq!(
            updater.intent_asset_name(),
            Some("xinghe-launcher-windows-x64-0.13.6-rollback.msi")
        );
        assert!(!updater.can_prepare(UpdateIntent::Upgrade));
        assert!(
            !updater
                .prepare_with(REPO, data.path(), UpdateIntent::Upgrade, |_, _| {
                    panic!("Normal prepare must not overlap a Rollback download")
                })
                .unwrap()
        );

        finish_tx.send(()).unwrap();
        wait_phase(&mut updater, Phase::Ready);
        assert_eq!(
            downloaded_asset.name,
            "xinghe-launcher-windows-x64-0.13.6-rollback.msi"
        );
        assert_eq!(
            updater.prepared.as_ref().unwrap().selected.asset.name,
            downloaded_asset.name
        );
        assert_eq!(updater.intent_tag(), Some("v0.13.6"));
    }

    #[test]
    fn stale_download_completion_cannot_replace_the_active_retry() {
        let mut updater = idle_updater();
        updater.set_test_candidates(Some(update_package("v99.0.0")), None);
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Upgrade, |_, _| {
                Err("network failed".into())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Failed);
        let stale_generation = updater.generation;
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Upgrade, move |_, temp| {
                started_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let stale_path = data.path().join("stale.msi");

        updater
            .tx
            .send(Completion::Downloaded {
                generation: stale_generation,
                result: Ok(PreparedPackage {
                    selected: update_package("v100.0.0"),
                    path: stale_path.clone(),
                }),
            })
            .unwrap();

        assert!(updater.tick().is_empty());
        assert_eq!(updater.phase(), Phase::Downloading);
        assert!(updater.verified_download_path().is_none());
        finish_tx.send(()).unwrap();
        wait_phase(&mut updater, Phase::Ready);
        assert_ne!(updater.verified_download_path(), Some(stale_path.as_path()));
        assert_eq!(updater.intent_tag(), Some("v99.0.0"));
    }

    #[test]
    fn rollback_download_failure_retains_candidate_for_retry() {
        let mut updater = idle_updater();
        updater.set_test_candidates(
            Some(update_package("v99.0.0")),
            Some(rollback_package("v0.13.6")),
        );
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let first_attempts = attempts.clone();
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Rollback, move |_, _| {
                first_attempts.fetch_add(1, Ordering::SeqCst);
                Err("network failed".into())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Failed);

        assert_eq!(updater.intent(), Some(UpdateIntent::Rollback));
        assert_eq!(updater.rollback_tag(), Some("v0.13.6"));
        assert!(updater.can_prepare(UpdateIntent::Rollback));
        assert!(updater.verified_download_path().is_none());
        let retry_attempts = attempts.clone();
        updater
            .prepare_with(
                REPO,
                data.path(),
                UpdateIntent::Rollback,
                move |asset, temp| {
                    retry_attempts.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(
                        asset.name,
                        "xinghe-launcher-windows-x64-0.13.6-rollback.msi"
                    );
                    std::fs::write(temp, b"abc").map_err(|e| e.to_string())
                },
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn cancelled_download_never_becomes_ready_and_can_be_retried() {
        let mut updater = idle_updater();
        updater.set_test_candidates(Some(update_package("v99.0.0")), None);
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Upgrade, move |_, temp| {
                started_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        updater.cancel_download();

        assert!(
            updater
                .transfer
                .as_ref()
                .unwrap()
                .cancelled
                .load(Ordering::SeqCst)
        );
        finish_tx.send(()).unwrap();
        wait_phase(&mut updater, Phase::Failed);
        assert!(updater.status.contains("cancelled"));
        assert!(updater.verified_download_path().is_none());
        assert!(updater.can_prepare(UpdateIntent::Upgrade));
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Upgrade, |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);
        assert!(updater.verified_download_path().is_some());
    }

    #[test]
    fn same_version_normal_and_rollback_packages_use_separate_cache_paths() {
        let release = release_with_assets(
            "v2.0.0",
            vec![
                asset_at("v2.0.0", "xinghe-launcher-windows-x64-2.0.0.msi"),
                rollback_asset("v2.0.0"),
            ],
        );
        let normal = selected_package(release.clone(), UpdateIntent::Upgrade);
        let rollback = selected_package(release, UpdateIntent::Rollback);
        let normal_identity = CacheIdentity::new(REPO, &normal.release, &normal.asset);
        let rollback_identity = CacheIdentity::new(REPO, &rollback.release, &rollback.asset);
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();

        let normal_path = obtain_cached_installer(
            &normal_identity,
            &normal.asset,
            data.path(),
            |asset, temp| {
                assert_eq!(asset.name, "xinghe-launcher-windows-x64-2.0.0.msi");
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            },
        )
        .unwrap();
        let rollback_path = obtain_cached_installer(
            &rollback_identity,
            &rollback.asset,
            data.path(),
            |asset, temp| {
                assert_eq!(asset.name, "xinghe-launcher-windows-x64-2.0.0-rollback.msi");
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            },
        )
        .unwrap();

        assert_ne!(normal_path, rollback_path);
        assert_eq!(std::fs::read(normal_path).unwrap(), b"abc");
        assert_eq!(std::fs::read(rollback_path).unwrap(), b"abc");
    }

    #[test]
    fn rollback_candidate_can_be_found_after_the_first_page() {
        let pages = [
            (1, vec![release("v0.13.8")]),
            (2, vec![rollback_release("v0.13.7")]),
            (3, vec![]),
        ];
        let mut requested = Vec::new();
        let releases = collect_pages(|page| {
            requested.push(page);
            Ok(pages
                .iter()
                .find(|(number, _)| *number == page)
                .unwrap()
                .1
                .clone())
        })
        .unwrap();
        let fetched = project_candidates(releases, "stable", None).unwrap();
        let rollback = select_previous_stable_rollback(&fetched.stable, REPO, "0.13.8").unwrap();

        assert_eq!(requested, vec![1, 2, 3]);
        assert_eq!(rollback.release.tag, "v0.13.7");
    }

    #[test]
    fn release_pagination_fails_closed_at_the_page_cap() {
        let mut requested = 0_u32;
        let error = collect_pages(|page| {
            requested += 1;
            assert!(page <= MAX_RELEASE_PAGES, "page {page} exceeded the cap");
            Ok(vec!["release"])
        })
        .unwrap_err();

        assert_eq!(requested, MAX_RELEASE_PAGES);
        assert!(error.contains("pagination limit"), "{error}");
    }

    #[test]
    fn page_collection_stops_on_a_later_page_error() {
        let mut requested = Vec::new();
        let error = collect_pages(|page| {
            requested.push(page);
            if page == 1 {
                Ok(vec![release("v0.13.8")])
            } else {
                Err("GitHub page failed".into())
            }
        })
        .unwrap_err();

        assert_eq!(requested, vec![1, 2]);
        assert_eq!(error, "GitHub page failed");
    }

    #[test]
    fn release_page_urls_request_one_hundred_items_per_page() {
        for page in [1, 2, 10] {
            assert_eq!(
                release_page_url(REPO, page).unwrap().as_str(),
                format!("https://api.github.com/repos/{REPO}/releases?per_page=100&page={page}")
            );
        }
        assert!(release_page_url("owner", 1).is_err());
        for repo in ["./repo", "../repo", "owner/.", "owner/.."] {
            assert!(release_page_url(repo, 1).is_err(), "{repo}");
        }
    }

    #[test]
    fn draft_releases_are_excluded_before_projection() {
        let page = serde_json::json!([
            { "draft": true },
            api_release("v0.13.7", false, false)
        ]);
        let releases = parse_release_page(&page, REPO).unwrap();
        let fetched = project_candidates(releases, "stable", None).unwrap();

        assert_eq!(release_tags(&fetched.updates), vec!["v0.13.7"]);
        assert_eq!(release_tags(&fetched.stable), vec!["v0.13.7"]);
    }

    #[test]
    fn draft_only_pages_do_not_end_pagination() {
        let pages = [
            (1, vec![serde_json::json!({ "draft": true })]),
            (2, vec![api_release("v0.13.7", false, false)]),
            (3, vec![]),
        ];
        let mut requested = Vec::new();
        let values = collect_pages(|page| {
            requested.push(page);
            Ok(pages
                .iter()
                .find(|(number, _)| *number == page)
                .unwrap()
                .1
                .clone())
        })
        .unwrap();
        let releases = parse_release_page(&serde_json::Value::Array(values), REPO).unwrap();

        assert_eq!(requested, vec![1, 2, 3]);
        assert_eq!(release_tags(&releases), vec!["v0.13.7"]);
    }

    #[test]
    fn stable_track_excludes_flagged_and_semver_prereleases() {
        let mut flagged_prerelease = release("v0.14.0-nightly.1");
        flagged_prerelease.prerelease = true;
        let mut unflagged_prerelease = release("v0.14.0-rc.1");
        unflagged_prerelease.prerelease = false;
        let fetched = project_candidates(
            vec![flagged_prerelease, unflagged_prerelease, release("v0.13.7")],
            "stable",
            None,
        )
        .unwrap();

        assert_eq!(release_tags(&fetched.updates), vec!["v0.13.7"]);
        assert_eq!(release_tags(&fetched.stable), vec!["v0.13.7"]);
    }

    #[test]
    fn nightly_track_uses_flagged_and_semver_prereleases() {
        let mut flagged_prerelease = release("v0.15.0");
        flagged_prerelease.prerelease = true;
        let mut unflagged_prerelease = release("v0.14.0-rc.1");
        unflagged_prerelease.prerelease = false;
        let fetched = project_candidates(
            vec![release("v0.13.7"), flagged_prerelease, unflagged_prerelease],
            "nightly",
            None,
        )
        .unwrap();

        assert_eq!(
            release_tags(&fetched.updates),
            vec!["v0.15.0", "v0.14.0-rc.1"]
        );
        assert_eq!(release_tags(&fetched.stable), vec!["v0.13.7"]);
    }

    #[test]
    fn pinned_track_uses_the_exact_case_sensitive_tag() {
        let releases = vec![
            release("v0.13.8"),
            release("v0.13.80"),
            release("v0.13.8-rc.1"),
        ];
        let fetched = project_candidates(releases.clone(), "pinned", Some("v0.13.8")).unwrap();
        let wrong_case = project_candidates(releases, "pinned", Some("V0.13.8")).unwrap();

        assert_eq!(release_tags(&fetched.updates), vec!["v0.13.8"]);
        assert!(wrong_case.updates.is_empty());
        assert!(project_candidates(Vec::new(), "pinned", None).is_err());
    }

    #[test]
    fn stable_rollback_candidates_are_independent_of_pinned_and_nightly_tracks() {
        let mut prerelease = rollback_release("v0.13.9-rc.1");
        prerelease.prerelease = true;
        let releases = vec![
            rollback_release("v0.13.8"),
            rollback_release("v0.13.7"),
            prerelease,
            rollback_release("v0.13.6"),
        ];

        for (track, pinned) in [
            ("stable", None),
            ("nightly", None),
            ("pinned", Some("v0.13.8")),
        ] {
            let fetched = project_candidates(releases.clone(), track, pinned).unwrap();
            assert_eq!(
                release_tags(&fetched.stable),
                vec!["v0.13.8", "v0.13.7", "v0.13.6"],
                "{track}"
            );
            let rollback =
                select_previous_stable_rollback(&fetched.stable, REPO, "0.13.8").unwrap();
            assert_eq!(rollback.release.tag, "v0.13.7", "{track}");
        }
    }

    #[test]
    fn malformed_release_pages_fail_closed() {
        let mut missing_draft = api_release("v0.13.8", false, false);
        missing_draft.as_object_mut().unwrap().remove("draft");
        let mut invalid_draft = api_release("v0.13.8", false, false);
        invalid_draft["draft"] = serde_json::json!("false");
        let mut missing_tag = api_release("v0.13.8", false, false);
        missing_tag.as_object_mut().unwrap().remove("tag_name");
        let mut missing_prerelease = api_release("v0.13.8", false, false);
        missing_prerelease
            .as_object_mut()
            .unwrap()
            .remove("prerelease");
        let mut invalid_assets = api_release("v0.13.8", false, false);
        invalid_assets["assets"] = serde_json::json!({});
        let mut missing_asset_name = api_release("v0.13.8", false, false);
        missing_asset_name["assets"][0]
            .as_object_mut()
            .unwrap()
            .remove("name");
        let mut invalid_size = api_release("v0.13.8", false, false);
        invalid_size["assets"][0]["size"] = serde_json::json!("3");
        let mut invalid_digest = api_release("v0.13.8", false, false);
        invalid_digest["assets"][0]["digest"] = serde_json::json!("sha256:not-hex");

        for (case, page) in [
            ("object instead of array", serde_json::json!({})),
            ("scalar release", serde_json::json!([42])),
            ("missing draft", serde_json::json!([missing_draft])),
            ("invalid draft", serde_json::json!([invalid_draft])),
            ("missing tag", serde_json::json!([missing_tag])),
            (
                "missing prerelease",
                serde_json::json!([missing_prerelease]),
            ),
            ("invalid assets", serde_json::json!([invalid_assets])),
            (
                "missing asset name",
                serde_json::json!([missing_asset_name]),
            ),
            ("invalid asset size", serde_json::json!([invalid_size])),
            ("invalid asset digest", serde_json::json!([invalid_digest])),
        ] {
            assert!(parse_release_page(&page, REPO).is_err(), "{case}");
        }
    }

    #[test]
    fn release_parser_rejects_invalid_asset_urls() {
        let name = normal_asset_name("v0.13.8");
        let base = format!("https://github.com/{REPO}/releases/download/v0.13.8/");
        for (case, url) in [
            ("malformed", "not a URL".to_owned()),
            (
                "relative",
                format!("/{REPO}/releases/download/v0.13.8/{name}"),
            ),
            (
                "scheme-relative",
                format!("//github.com/{REPO}/releases/download/v0.13.8/{name}"),
            ),
            (
                "HTTP",
                format!("http://github.com/{REPO}/releases/download/v0.13.8/{name}"),
            ),
            (
                "foreign host",
                format!("https://example.com/{REPO}/releases/download/v0.13.8/{name}"),
            ),
            (
                "foreign repository",
                format!("https://github.com/other/launcher/releases/download/v0.13.8/{name}"),
            ),
            (
                "wrong tag",
                format!("https://github.com/{REPO}/releases/download/v0.13.7/{name}"),
            ),
            ("wrong asset", format!("{base}other.msi")),
            (
                "userinfo",
                format!("https://user@github.com/{REPO}/releases/download/v0.13.8/{name}"),
            ),
            (
                "port",
                format!("https://github.com:444/{REPO}/releases/download/v0.13.8/{name}"),
            ),
            ("query", format!("{base}{name}?download=1")),
            ("fragment", format!("{base}{name}#msi")),
            ("dot segment", format!("{base}../v0.13.8/{name}")),
            (
                "encoded dot segment",
                format!("{base}%2e%2e/v0.13.8/{name}"),
            ),
            (
                "backslash",
                format!("https://github.com\\{REPO}/releases/download/v0.13.8/{name}"),
            ),
            ("trailing whitespace", format!("{base}{name} ")),
        ] {
            let mut release = api_release("v0.13.8", false, false);
            release["assets"][0]["browser_download_url"] = serde_json::json!(url);
            assert!(
                parse_release_page(&serde_json::json!([release]), REPO).is_err(),
                "{case}"
            );
        }
    }

    #[test]
    fn release_parser_rejects_invalid_html_urls() {
        let base = format!("https://github.com/{REPO}/releases/tag/");
        for (case, url) in [
            ("malformed", "not a URL".to_owned()),
            ("empty", String::new()),
            ("relative", format!("/{REPO}/releases/tag/v0.13.8")),
            (
                "HTTP",
                format!("http://github.com/{REPO}/releases/tag/v0.13.8"),
            ),
            (
                "foreign host",
                format!("https://example.com/{REPO}/releases/tag/v0.13.8"),
            ),
            (
                "foreign repository",
                "https://github.com/other/launcher/releases/tag/v0.13.8".to_owned(),
            ),
            (
                "wrong tag",
                format!("https://github.com/{REPO}/releases/tag/v0.13.7"),
            ),
            (
                "asset path",
                format!("https://github.com/{REPO}/releases/download/v0.13.8/asset.msi"),
            ),
            (
                "userinfo",
                format!("https://user@github.com/{REPO}/releases/tag/v0.13.8"),
            ),
            (
                "port",
                format!("https://github.com:444/{REPO}/releases/tag/v0.13.8"),
            ),
            (
                "query",
                format!("https://github.com/{REPO}/releases/tag/v0.13.8?tab=readme"),
            ),
            (
                "fragment",
                format!("https://github.com/{REPO}/releases/tag/v0.13.8#notes"),
            ),
            ("dot segment", format!("{base}v0.13.7/../v0.13.8")),
            (
                "encoded dot segment",
                format!("{base}v0.13.7/%2e%2e/v0.13.8"),
            ),
            (
                "trailing whitespace",
                format!("https://github.com/{REPO}/releases/tag/v0.13.8 "),
            ),
        ] {
            let mut release = api_release("v0.13.8", false, false);
            release["html_url"] = serde_json::json!(url);
            assert!(
                parse_release_page(&serde_json::json!([release]), REPO).is_err(),
                "{case}"
            );
        }

        let mut non_string = api_release("v0.13.8", false, false);
        non_string["html_url"] = serde_json::json!(42);
        assert!(parse_release_page(&serde_json::json!([non_string]), REPO).is_err());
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
        updater.set_test_candidates(Some(update_package("v99.0.0")), None);
        updater.dismiss();

        let error = updater
            .check_with("owner", "stable", None, |_, _, _| {
                panic!("invalid repo must not fetch")
            })
            .unwrap_err();

        assert!(error.contains("repository"), "{error}");
        assert_eq!(updater.phase(), Phase::Failed);
        assert!(updater.update_candidate.is_none());
        assert!(updater.rollback_candidate.is_none());
        assert!(!updater.has_update());
        assert!(!updater.can_prepare(UpdateIntent::Upgrade));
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
        updater.set_test_candidates(Some(update_package("v99.0.0")), None);
        let error = updater
            .prepare_with(
                "owner/launcher",
                data.path(),
                UpdateIntent::Upgrade,
                |_, _| panic!("diagnostic updates must not download assets"),
            )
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
        updater.intent = Some(UpdateIntent::Upgrade);
        updater.prepared = Some(PreparedPackage {
            selected: update_package("v99.0.0"),
            path: data.path().join("missing.msi"),
        });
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
            &[
                release("v0.9.0"),
                release(env!("CARGO_PKG_VERSION")),
                release("v99.0.0"),
            ],
            REPO,
            "1.0.0",
        )
        .unwrap();
        assert_eq!(selected.unwrap().release.tag, "v99.0.0");

        for tag in ["v1.0.0", "v0.9.0"] {
            assert!(
                select_update(&[release(tag)], REPO, "1.0.0")
                    .unwrap()
                    .is_none()
            );
        }
        assert!(select_update(&[release("not-a-version")], REPO, "1.0.0").is_err());
    }

    #[test]
    fn reports_no_compatible_release_separately_from_up_to_date() {
        let mut incompatible = release("v2.0.0");
        incompatible.assets.clear();
        assert!(select_update(&[incompatible], REPO, "1.0.0").is_err());
    }

    #[test]
    fn normal_selector_rejects_rollback_asset_even_when_it_is_first() {
        let release = release_with_assets(
            "v0.13.8",
            vec![
                asset("xinghe-launcher-windows-x64-0.13.8-rollback.msi"),
                asset("xinghe-launcher-windows-x64-0.13.8.msi"),
            ],
        );
        let selected = select_update(&[release], REPO, "0.13.7").unwrap().unwrap();
        assert_eq!(
            selected.asset.name,
            "xinghe-launcher-windows-x64-0.13.8.msi"
        );
    }

    #[test]
    fn normal_selector_requires_exact_case_sensitive_filename() {
        for name in [
            "xinghe-launcher-windows-x64-0.13.7.msi",
            "xinghe-launcher-windows-x64-0.13.8-rollback.msi",
            "xinghe-launcher-windows-x64-0.13.8.MSI",
            "Xinghe-launcher-windows-x64-0.13.8.msi",
            "xinghe-launcher-windows-x64.msi",
        ] {
            let release = release_with_assets("v0.13.8", vec![asset(name)]);
            assert!(
                select_update(&[release], REPO, "0.13.7").is_err(),
                "accepted incorrect asset name {name}"
            );
        }
    }

    #[test]
    fn normal_selector_uses_the_parsed_version_in_the_exact_filename() {
        let release = release_with_assets(
            "release-v2.0.0",
            vec![asset_at(
                "release-v2.0.0",
                "xinghe-launcher-windows-x64-2.0.0.msi",
            )],
        );
        let selected = select_update(&[release], REPO, "1.9.0").unwrap().unwrap();
        assert_eq!(selected.release.tag, "release-v2.0.0");
        assert_eq!(selected.asset.name, "xinghe-launcher-windows-x64-2.0.0.msi");
    }

    #[test]
    fn normal_selector_requires_exact_tag_segment_and_url_basename() {
        let name = normal_asset_name("v0.13.8");
        for url in [
            format!(
                "https://github.com/{REPO}/releases/download/v0.13.7/xinghe-launcher-windows-x64-0.13.8.msi"
            ),
            format!(
                "https://github.com/{REPO}/releases/download/v0.13.8/xinghe-launcher-windows-x64-0.13.8.msi.backup"
            ),
            format!(
                "https://github.com/{REPO}/releases/download/v0.13.8/xinghe-launcher-windows-x64-0.13.8-rollback.msi"
            ),
        ] {
            let mut incorrect = asset(&name);
            incorrect.url = url.clone();
            let release = release_with_assets("v0.13.8", vec![incorrect]);
            assert!(select_update(&[release], REPO, "0.13.7").is_err(), "{url}");
        }
    }

    #[test]
    fn normal_selector_rejects_untrusted_or_ambiguous_asset_urls() {
        let name = normal_asset_name("v0.13.8");
        for url in [
            format!("https://github.com/other/launcher/releases/download/v0.13.8/{name}"),
            format!("https://example.com/releases/download/v0.13.8/{name}"),
            format!("http://github.com/{REPO}/releases/download/v0.13.8/{name}"),
            format!("https://user@github.com/{REPO}/releases/download/v0.13.8/{name}"),
            format!("https://github.com:444/{REPO}/releases/download/v0.13.8/{name}"),
            format!("https://github.com/{REPO}/releases/download/v0.13.8/{name}?download=1"),
            format!("https://github.com/{REPO}/releases/download/v0.13.8/{name}#msi"),
            format!("https://github.com/{REPO}/releases/download/v0.13.8/{name}%2Ebackup"),
            format!("https://github.com/{REPO}/releases/download/v0.13.8/../{name}"),
            format!("https://github.com/{REPO}/releases/download/v0.13.8/./{name}"),
        ] {
            let mut incorrect = asset(&name);
            incorrect.url = url.clone();
            let release = release_with_assets("v0.13.8", vec![incorrect]);
            assert!(select_update(&[release], REPO, "0.13.7").is_err(), "{url}");
        }
    }

    #[test]
    fn normal_selector_rejects_ascii_whitespace_or_control_characters_in_asset_urls() {
        let name = normal_asset_name("v0.13.8");
        let base = format!("https://github.com/{REPO}/releases/download/v0.13.8/");
        let mut accepted = Vec::new();
        for (case, url) in [
            (
                "embedded newline",
                format!("{base}xinghe-launcher-windows-x64-0.13.8.\nmsi"),
            ),
            (
                "embedded tab",
                format!("{base}xinghe-launcher-windows-x64-0.13.8.\tmsi"),
            ),
            ("trailing whitespace", format!("{base}{name} ")),
        ] {
            let mut incorrect = asset(&name);
            incorrect.url = url.clone();
            let release = release_with_assets("v0.13.8", vec![incorrect]);
            if select_update(&[release], REPO, "0.13.7").is_ok() {
                accepted.push((case, url));
            }
        }
        assert!(
            accepted.is_empty(),
            "accepted non-canonical asset URLs: {accepted:?}"
        );
    }

    #[test]
    fn normal_selector_requires_positive_size_and_valid_sha256() {
        let name = normal_asset_name("v0.13.8");
        let valid = asset(&name);
        let mut missing_digest = valid.clone();
        missing_digest.sha256 = None;
        let mut zero_size = valid.clone();
        zero_size.size = 0;
        let mut short_digest = valid.clone();
        short_digest.sha256 = Some("a".repeat(63));
        let mut non_hex_digest = valid.clone();
        non_hex_digest.sha256 = Some(format!("{}g", "a".repeat(63)));

        for (case, incorrect) in [
            ("missing digest", missing_digest),
            ("zero size", zero_size),
            ("short digest", short_digest),
            ("non-hex digest", non_hex_digest),
        ] {
            let release = release_with_assets("v0.13.8", vec![incorrect]);
            let error = select_update(&[release], REPO, "0.13.7").unwrap_err();
            assert!(
                error.contains("SHA256") || error.contains("size"),
                "{case}: {error}"
            );
        }

        let mut uppercase_digest = valid;
        uppercase_digest.sha256 = Some(SHA256.to_ascii_uppercase());
        let release = release_with_assets("v0.13.8", vec![uppercase_digest]);
        assert!(select_update(&[release], REPO, "0.13.7").is_ok());
    }

    #[test]
    fn normal_selector_chooses_the_highest_valid_version() {
        let mut invalid_newer = release("v0.14.0");
        invalid_newer.assets.clear();
        let selected = select_update(
            &[release("v0.13.7"), invalid_newer, release("v0.13.9")],
            REPO,
            "0.13.6",
        )
        .unwrap()
        .unwrap();
        assert_eq!(selected.release.tag, "v0.13.9");
    }

    #[test]
    fn rollback_selector_rejects_normal_msi_and_never_falls_back_to_n2() {
        let n1 = release_with_assets(
            "v0.13.7",
            vec![asset_at(
                "v0.13.7",
                "xinghe-launcher-windows-x64-0.13.7.msi",
            )],
        );
        let n2 = rollback_release("v0.13.6");
        let error = select_previous_stable_rollback(&[n1, n2], REPO, "0.13.8").unwrap_err();
        assert!(error.contains("0.13.7"));
        assert!(!error.contains("0.13.6-rollback"));
    }

    #[test]
    fn rollback_selector_errors_name_n1_when_its_asset_is_missing_or_invalid() {
        let name = "xinghe-launcher-windows-x64-0.13.7-rollback.msi";
        let mut missing_digest = rollback_release("v0.13.7");
        missing_digest.assets[0].sha256 = None;
        let mut zero_size = rollback_release("v0.13.7");
        zero_size.assets[0].size = 0;
        let mut wrong_tag = rollback_release("v0.13.7");
        wrong_tag.assets[0].url =
            format!("https://github.com/{REPO}/releases/download/v0.13.6/{name}");
        let mut wrong_basename = rollback_release("v0.13.7");
        wrong_basename.assets[0].url = format!(
            "https://github.com/{REPO}/releases/download/v0.13.7/xinghe-launcher-windows-x64-0.13.7.msi"
        );
        let mut query = rollback_release("v0.13.7");
        query.assets[0].url.push_str("?download=1");

        for (case, n1) in [
            ("missing asset", release_with_assets("v0.13.7", vec![])),
            (
                "case-sensitive name",
                release_with_assets(
                    "v0.13.7",
                    vec![asset_at(
                        "v0.13.7",
                        "xinghe-launcher-windows-x64-0.13.7-ROLLBACK.msi",
                    )],
                ),
            ),
            ("missing digest", missing_digest),
            ("zero size", zero_size),
            ("wrong tag", wrong_tag),
            ("wrong URL basename", wrong_basename),
            ("query", query),
        ] {
            let error =
                select_previous_stable_rollback(&[n1, rollback_release("v0.13.6")], REPO, "0.13.8")
                    .unwrap_err();
            assert!(error.contains("0.13.7"), "{case}: {error}");
            assert!(!error.contains("0.13.6-rollback"), "{case}: {error}");
        }
    }

    #[test]
    fn rollback_selector_chooses_the_highest_stable_version_below_current() {
        let mut flagged_prerelease = rollback_release("v0.13.9");
        flagged_prerelease.prerelease = true;
        let selected = select_previous_stable_rollback(
            &[
                rollback_release("v0.13.7"),
                rollback_release("v0.14.0"),
                rollback_release("v0.13.10-rc.1"),
                flagged_prerelease,
                rollback_release("v0.14.1"),
                rollback_release("v0.13.8"),
            ],
            REPO,
            "0.14.0",
        )
        .unwrap();
        assert_eq!(selected.release.tag, "v0.13.8");
        assert_eq!(
            selected.asset.name,
            "xinghe-launcher-windows-x64-0.13.8-rollback.msi"
        );
    }

    #[test]
    fn rollback_selector_uses_only_the_immediate_previous_stable_candidate() {
        let selected = select_previous_stable_rollback(
            &[rollback_release("v0.13.6"), rollback_release("v0.13.7")],
            REPO,
            "0.13.8",
        )
        .unwrap();
        assert_eq!(selected.release.tag, "v0.13.7");
    }

    #[test]
    fn prepare_rejects_a_rollback_only_release_before_downloading() {
        let mut updater = Updater::new(Capabilities::ordinary(false));
        updater.update_candidate = Some(SelectedPackage {
            release: release_with_assets("v2.0.0", vec![rollback_asset("v2.0.0")]),
            asset: rollback_asset("v2.0.0"),
        });
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();

        let error = updater
            .prepare_with(REPO, data.path(), UpdateIntent::Upgrade, |_, _| {
                panic!("a rollback-only release must not be downloaded as a Normal update")
            })
            .unwrap_err();

        assert!(error.contains("Normal"), "{error}");
        assert_eq!(updater.phase(), Phase::Idle);
        assert!(updater.active.is_none());
        assert!(!data.path().join("updates").exists());
    }

    #[test]
    fn prepare_downloads_the_exact_normal_asset_when_rollback_is_first() {
        let mut updater = Updater::new(Capabilities::ordinary(false));
        let release = release_with_assets(
            "v2.0.0",
            vec![rollback_asset("v2.0.0"), release("v2.0.0").assets.remove(0)],
        );
        updater.update_candidate = Some(selected_package(release, UpdateIntent::Upgrade));
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();

        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Upgrade, |asset, temp| {
                assert_eq!(asset.name, "xinghe-launcher-windows-x64-2.0.0.msi");
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);
        assert!(updater.verified_download_path().is_some());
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
        let InstallFailure::Installer(message) = error else {
            panic!("an MSI failure must be classified as an installer failure");
        };
        assert!(message.contains("1603"));
        assert!(!relaunched);

        let error = run_install_with(
            &path,
            |_| Ok(0),
            || Err("could not start replacement".into()),
        )
        .unwrap_err();
        let InstallFailure::Relaunch(message) = error else {
            panic!("a failure after MSI success must be classified as a relaunch failure");
        };
        assert!(message.contains("could not start replacement"));
    }

    fn prepared_package_with_valid_file(data: &Path) -> PreparedPackage {
        let path = data.join("verified.msi");
        std::fs::write(&path, b"abc").unwrap();
        PreparedPackage {
            selected: update_package("v99.0.0"),
            path,
        }
    }

    fn restart_with_prepared(
        prepared: PreparedPackage,
        install: impl FnOnce(&Path) -> Result<i32, String>,
        relaunch: impl FnOnce() -> Result<(), String>,
    ) -> Result<MsiExit, InstallFailure> {
        run_install_with_verified(&prepared.path, &prepared.selected.asset, install, relaunch)
    }

    #[test]
    fn prepared_package_is_interaction_busy_but_not_active_work() {
        let data = tempfile::tempdir().unwrap();
        for phase in [Phase::Ready, Phase::Failed, Phase::RestartRequired] {
            let mut updater = idle_updater();
            updater.prepared = Some(prepared_package_with_valid_file(data.path()));
            updater.phase = phase;
            assert!(updater.is_busy(), "{phase:?}");
            assert!(!updater.has_active_worker(), "{phase:?}");
        }

        let mut updater = idle_updater();
        updater.active = Some(Worker::Check(1));
        assert!(updater.has_active_worker());
    }

    #[test]
    fn tampering_after_ready_prevents_installer_invocation() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let prepared = prepared_package_with_valid_file(data.path());
        std::fs::write(&prepared.path, b"tampered").unwrap();
        let installed = AtomicBool::new(false);
        let relaunched = AtomicBool::new(false);

        let result = restart_with_prepared(
            prepared,
            |_| {
                installed.store(true, Ordering::SeqCst);
                Ok(0)
            },
            || {
                relaunched.store(true, Ordering::SeqCst);
                Ok(())
            },
        );

        assert!(result.is_err());
        assert!(!installed.load(Ordering::SeqCst));
        assert!(!relaunched.load(Ordering::SeqCst));
    }

    #[test]
    fn same_size_tampering_after_ready_prevents_installer_invocation() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let prepared = prepared_package_with_valid_file(data.path());
        std::fs::write(&prepared.path, b"xyz").unwrap();
        let installed = AtomicBool::new(false);

        let result = restart_with_prepared(
            prepared,
            |_| {
                installed.store(true, Ordering::SeqCst);
                Ok(0)
            },
            || panic!("a corrupt package must not relaunch the launcher"),
        );

        assert!(result.is_err());
        assert!(!installed.load(Ordering::SeqCst));
    }

    #[cfg(windows)]
    #[test]
    fn installer_callback_cannot_replace_or_write_verified_msi() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let prepared = prepared_package_with_valid_file(data.path());
        let path = prepared.path.clone();
        let replacement = data.path().join("replacement.msi");
        std::fs::write(&replacement, b"xyz").unwrap();
        let mut write_result = None;
        let mut replacement_result = None;

        let outcome = restart_with_prepared(
            prepared,
            |installer_path| {
                write_result = Some(std::fs::write(installer_path, b"xyz"));
                replacement_result = Some(std::fs::rename(&replacement, installer_path));
                Ok(0)
            },
            || Ok(()),
        );

        assert_eq!(outcome.unwrap(), MsiExit::Success);
        let write_blocked = write_result.as_ref().is_some_and(|result| result.is_err());
        let replacement_blocked = replacement_result
            .as_ref()
            .is_some_and(|result| result.is_err());
        assert!(
            write_blocked && replacement_blocked,
            "verified MSI was mutable during installation: write={write_result:?}, replacement={replacement_result:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
    }

    #[test]
    fn verified_package_is_installed_and_relaunched() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let prepared = prepared_package_with_valid_file(data.path());
        let expected_path = prepared.path.clone();
        let installed = AtomicBool::new(false);
        let relaunched = AtomicBool::new(false);

        let outcome = restart_with_prepared(
            prepared,
            |path| {
                assert_eq!(path, expected_path);
                installed.store(true, Ordering::SeqCst);
                Ok(0)
            },
            || {
                relaunched.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(outcome, MsiExit::Success);
        assert!(installed.load(Ordering::SeqCst));
        assert!(relaunched.load(Ordering::SeqCst));
    }

    #[test]
    fn install_verification_failure_clears_prepared_for_a_fresh_download() {
        let (mut updater, _data) = downloaded_updater();
        let path = updater.verified_download_path().unwrap().to_path_buf();
        std::fs::write(&path, b"tampered").unwrap();
        let installed = Arc::new(AtomicBool::new(false));
        let worker_installed = Arc::clone(&installed);

        updater
            .restart_with(
                move |_| {
                    worker_installed.store(true, Ordering::SeqCst);
                    Err("installer must not run".into())
                },
                || panic!("verification failure must not relaunch"),
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Failed);

        assert!(!installed.load(Ordering::SeqCst));
        assert!(updater.verified_download_path().is_none());
        assert!(updater.prepared.is_none());
        assert!(updater.can_prepare(UpdateIntent::Upgrade));
        let downloads = Arc::new(AtomicUsize::new(0));
        let worker_downloads = Arc::clone(&downloads);
        updater
            .prepare_with(REPO, _data.path(), UpdateIntent::Upgrade, move |_, temp| {
                worker_downloads.fetch_add(1, Ordering::SeqCst);
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);
        assert_eq!(downloads.load(Ordering::SeqCst), 1);
        assert!(updater.verified_download_path().is_some());
    }

    #[test]
    fn msi_failure_retains_the_verified_package_for_install_retry() {
        let (mut updater, _data) = downloaded_updater();
        let path = updater.verified_download_path().unwrap().to_path_buf();
        let installs = Arc::new(AtomicUsize::new(0));
        let relaunches = Arc::new(AtomicUsize::new(0));
        let first_installs = Arc::clone(&installs);
        updater
            .restart_with(
                move |_| {
                    first_installs.fetch_add(1, Ordering::SeqCst);
                    Ok(1603)
                },
                || panic!("a failed MSI must not relaunch"),
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Failed);

        assert_eq!(updater.verified_download_path(), Some(path.as_path()));
        assert!(updater.can_restart());
        let retry_installs = Arc::clone(&installs);
        let worker_relaunches = Arc::clone(&relaunches);
        updater
            .restart_with(
                move |_| {
                    retry_installs.fetch_add(1, Ordering::SeqCst);
                    Ok(0)
                },
                move || {
                    worker_relaunches.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Restarting);
        assert_eq!(installs.load(Ordering::SeqCst), 2);
        assert_eq!(relaunches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn relaunch_failure_retries_only_relaunch_after_msi_success() {
        let (mut updater, _data) = downloaded_updater();
        let installs = Arc::new(AtomicUsize::new(0));
        let relaunches = Arc::new(AtomicUsize::new(0));
        let first_installs = Arc::clone(&installs);
        let first_relaunches = Arc::clone(&relaunches);
        updater
            .restart_with(
                move |_| {
                    first_installs.fetch_add(1, Ordering::SeqCst);
                    Ok(0)
                },
                move || {
                    first_relaunches.fetch_add(1, Ordering::SeqCst);
                    Err("replacement could not start".into())
                },
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Failed);

        assert_eq!(installs.load(Ordering::SeqCst), 1);
        assert_eq!(relaunches.load(Ordering::SeqCst), 1);
        assert!(updater.can_restart());
        let retry_installs = Arc::clone(&installs);
        let retry_relaunches = Arc::clone(&relaunches);
        updater
            .restart_with(
                move |_| {
                    retry_installs.fetch_add(1, Ordering::SeqCst);
                    Ok(0)
                },
                move || {
                    retry_relaunches.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Restarting);

        assert_eq!(installs.load(Ordering::SeqCst), 1);
        assert_eq!(relaunches.load(Ordering::SeqCst), 2);
        assert!(!updater.can_restart());
    }

    #[test]
    fn successful_install_cannot_be_started_again() {
        let (mut updater, _data) = downloaded_updater();
        updater.restart_with(|_| Ok(0), || Ok(())).unwrap();
        wait_phase(&mut updater, Phase::Restarting);
        assert!(!updater.can_restart());
        let installs = Arc::new(AtomicUsize::new(0));
        let worker_installs = Arc::clone(&installs);

        let started = updater
            .restart_with(
                move |_| {
                    worker_installs.fetch_add(1, Ordering::SeqCst);
                    Ok(1603)
                },
                || panic!("a second install must not relaunch"),
            )
            .unwrap();

        assert!(!started);
        assert_eq!(installs.load(Ordering::SeqCst), 0);
        assert_eq!(updater.phase(), Phase::Restarting);
    }

    #[test]
    fn stale_install_completion_cannot_finish_the_active_retry() {
        let (mut updater, _data) = downloaded_updater();
        updater
            .restart_with(|_| Ok(1603), || panic!("a failed MSI must not relaunch"))
            .unwrap();
        wait_phase(&mut updater, Phase::Failed);
        let stale_generation = updater.generation;
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        updater
            .restart_with(
                move |_| {
                    started_tx.send(()).unwrap();
                    finish_rx.recv().unwrap();
                    Ok(3010)
                },
                || panic!("reboot-required must not relaunch"),
            )
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        updater
            .tx
            .send(Completion::Installed {
                generation: stale_generation,
                result: Ok(MsiExit::Success),
            })
            .unwrap();

        assert!(updater.tick().is_empty());
        assert_eq!(updater.phase(), Phase::Installing);
        finish_tx.send(()).unwrap();
        wait_phase(&mut updater, Phase::RestartRequired);
    }

    #[test]
    fn wrong_size_download_is_not_promoted_to_cache() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let key = identity();
        let cached = key.path(data.path());
        let error = obtain_cached_installer(
            &key,
            &release("v2.0.0").assets[0],
            data.path(),
            |_, temp| std::fs::write(temp, b"abcd").map_err(|e| e.to_string()),
        )
        .unwrap_err();

        assert!(error.contains("size"), "{error}");
        assert!(!cached.exists());
        assert_eq!(
            std::fs::read_dir(data.path().join("updates"))
                .unwrap()
                .count(),
            0
        );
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
        let error = select_update(&[unverified], REPO, "1.0.0").unwrap_err();
        assert!(error.contains("SHA256"), "{error}");
    }

    #[test]
    fn verify_installer_rejects_zero_expected_size() {
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = data.path().join("empty.msi");
        std::fs::write(&path, []).unwrap();
        let mut asset = release("v2.0.0").assets.remove(0);
        asset.size = 0;
        asset.sha256 =
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into());

        let error = verify_installer(&path, &asset).unwrap_err();

        assert!(error.contains("positive size"), "{error}");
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
                    Ok(fetched(vec![release("v99.0.0")]))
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
                        Ok(fetched(vec![release_in_repo(
                            "latest/launcher",
                            "v100.0.0",
                        )]))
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
                result: Ok(fetched(vec![release("v101.0.0")])),
                repo: "owner/launcher".into(),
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
                .prepare_with(
                    "owner/launcher",
                    data.path(),
                    UpdateIntent::Upgrade,
                    move |_, temp| {
                        finish_rx.recv().unwrap();
                        std::fs::write(temp, b"abc").map_err(|e| e.to_string())
                    }
                )
                .unwrap()
        );
        let generation = updater.generation;
        let status = updater.status.clone();

        updater.dismiss();

        assert_eq!(updater.phase(), Phase::Downloading);
        assert!(updater.has_update());
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert!(updater.verified_download_path().is_none());
        assert_eq!(updater.generation, generation);
        assert_eq!(updater.status, status);
        assert!(!updater.can_prepare(UpdateIntent::Upgrade));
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
        assert!(updater.verified_download_path().is_none());

        updater.dismiss();

        assert!(!updater.has_update());
        assert_eq!(updater.release_tag(), None);
        assert!(updater.verified_download_path().is_none());
        assert!(!updater.can_prepare(UpdateIntent::Upgrade));
        assert!(!updater.can_restart());
    }

    #[test]
    fn dismiss_preserves_prepared_and_reboot_required_updates() {
        let (mut updater, _data) = downloaded_updater();
        let download = updater.verified_download_path().map(Path::to_path_buf);
        let status = updater.status.clone();

        updater.dismiss();

        assert_eq!(updater.phase(), Phase::Ready);
        assert!(updater.has_update());
        assert_eq!(updater.release_tag(), Some("v99.0.0"));
        assert_eq!(updater.verified_download_path(), download.as_deref());
        assert_eq!(updater.status, status);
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
        assert_eq!(updater.verified_download_path(), download.as_deref());
        assert_eq!(updater.status, status);
        assert!(!updater.can_restart());
    }

    #[test]
    fn check_preserves_a_ready_installer() {
        let (mut updater, _data) = downloaded_updater();
        let download = updater.verified_download_path().map(Path::to_path_buf);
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
        assert_eq!(updater.verified_download_path(), download.as_deref());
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
        let download = updater.verified_download_path().map(Path::to_path_buf);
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
        assert_eq!(updater.verified_download_path(), download.as_deref());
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
                Ok(fetched(vec![release("v99.0.0")]))
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Available);
        let stale_generation = updater.generation;

        let (finish_tx, finish_rx) = mpsc::channel();
        updater
            .check_with("owner/launcher", "stable", None, move |_, _, _| {
                finish_rx.recv().unwrap();
                Ok(fetched(vec![release("v100.0.0")]))
            })
            .unwrap();
        updater
            .tx
            .send(Completion::Checked {
                generation: stale_generation,
                result: Ok(fetched(vec![release("v101.0.0")])),
                repo: "owner/launcher".into(),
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
                .prepare_with(
                    "owner/launcher",
                    data.path(),
                    UpdateIntent::Upgrade,
                    move |_, temp| {
                        worker_calls.fetch_add(1, Ordering::SeqCst);
                        started_tx.send(()).unwrap();
                        finish_rx.recv().unwrap();
                        std::fs::write(temp, b"abc").map_err(|e| e.to_string())
                    }
                )
                .unwrap()
        );
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let generation = updater.generation;
        assert!(
            !updater
                .prepare_with(
                    "other/launcher",
                    data.path(),
                    UpdateIntent::Upgrade,
                    |_, _| { panic!("a duplicate prepare must not start another download") }
                )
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
            .prepare_with(
                "owner/launcher",
                data.path(),
                UpdateIntent::Upgrade,
                |_, _| Err("network failed".into()),
            )
            .unwrap();
        let events = wait_phase(&mut updater, Phase::Failed);
        assert_eq!(
            events,
            vec![UpdaterEvent::Failed {
                message: "network failed".into()
            }]
        );
        assert!(updater.has_update());
        assert!(updater.can_prepare(UpdateIntent::Upgrade));
        assert!(!updater.can_restart());
    }

    #[test]
    fn install_runs_in_a_worker_and_ui_polls_completion() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with(
                "owner/launcher",
                data.path(),
                UpdateIntent::Upgrade,
                |_, temp| std::fs::write(temp, b"abc").map_err(|e| e.to_string()),
            )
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
    fn rollback_success_reports_rollback_restarting_status() {
        let mut updater = idle_updater();
        updater.set_test_candidates(None, Some(rollback_package("v0.13.6")));
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Rollback, |_, temp| {
                std::fs::write(temp, b"abc").map_err(|e| e.to_string())
            })
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);

        updater.restart_with(|_| Ok(0), || Ok(())).unwrap();
        let events = wait_phase(&mut updater, Phase::Restarting);

        assert_eq!(
            events,
            vec![UpdaterEvent::Installed {
                reboot_required: false
            }]
        );
        assert_eq!(
            updater.status,
            "Rollback installed. Restarting Xinghe Launcher…"
        );
        assert_eq!(updater.intent(), Some(UpdateIntent::Rollback));
        assert_eq!(updater.intent_tag(), Some("v0.13.6"));
        assert!(updater.msi_installed);
        assert!(!updater.can_restart());
    }

    #[test]
    fn rollback_reboot_required_reports_rollback_restart_status() {
        let mut updater = idle_updater();
        updater.set_test_candidates(None, Some(rollback_package("v0.13.6")));
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with(REPO, data.path(), UpdateIntent::Rollback, |_, temp| {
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
        assert_eq!(
            updater.status,
            "Rollback installed. Restart your computer to finish the rollback."
        );
        assert_eq!(updater.intent(), Some(UpdateIntent::Rollback));
        assert_eq!(updater.intent_tag(), Some("v0.13.6"));
        assert!(updater.msi_installed);
        assert!(!updater.can_restart());
    }

    #[test]
    fn reboot_required_completion_is_not_a_failure() {
        let mut updater = ready_updater();
        let data = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        updater
            .prepare_with(
                "owner/launcher",
                data.path(),
                UpdateIntent::Upgrade,
                |_, temp| std::fs::write(temp, b"abc").map_err(|e| e.to_string()),
            )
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
            .prepare_with(
                "owner/launcher",
                data.path(),
                UpdateIntent::Upgrade,
                |_, temp| std::fs::write(temp, b"abc").map_err(|e| e.to_string()),
            )
            .unwrap();
        wait_phase(&mut updater, Phase::Ready);

        updater
            .restart_with(|_| Ok(1603), || panic!("failed install must not relaunch"))
            .unwrap();
        let events = wait_phase(&mut updater, Phase::Failed);
        assert!(matches!(events.as_slice(), [UpdaterEvent::Failed { .. }]));
        assert!(updater.verified_download_path().is_some());
        assert!(updater.can_restart());
    }
}
