use crate::{
    Capabilities,
    model::{self, Asset, CatalogApp, Installed, Release, Settings, State},
};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub struct RecoveryNotice {
    pub id: String,
    pub preserved: Vec<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct DiscoveryResult {
    pub installed: BTreeMap<String, Installed>,
    pub recovery: Vec<RecoveryNotice>,
    pub complete: bool,
    pub confirmed_removed: BTreeSet<String>,
}

#[derive(Debug)]
pub enum Event {
    Discovered {
        installed: BTreeMap<String, Installed>,
        recovery: Vec<RecoveryNotice>,
        complete: bool,
        confirmed_removed: BTreeSet<String>,
    },
    Release {
        generation: u64,
        id: String,
        release: Option<Release>,
        error: Option<String>,
    },
    CheckFinished {
        generation: u64,
        errors: Vec<String>,
    },
    History {
        id: String,
        releases: Vec<Release>,
        error: Option<String>,
    },
    Progress {
        id: String,
        downloaded: u64,
        total: u64,
        phase: String,
    },
    Installed {
        id: String,
        installed: Installed,
        preserved: Vec<PathBuf>,
        recovery: Vec<RecoveryNotice>,
    },
    Removed {
        id: String,
        preserved: Vec<PathBuf>,
        warning: Option<String>,
    },
    MsiRemovalPending {
        id: String,
    },
    Error {
        id: String,
        message: String,
        recovery: Vec<RecoveryNotice>,
    },
}
#[derive(Default)]
pub struct TransferControl {
    pub paused: AtomicBool,
    pub cancelled: AtomicBool,
}
// A fixed worker pool keeps repeated UI requests from creating unbounded threads.
type Job = Box<dyn FnOnce() + Send + 'static>;
static PACKAGE_MUTATION: Mutex<()> = Mutex::new(());
fn spawn(job: impl FnOnce() + Send + 'static) {
    static POOL: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for n in 0..4 {
            let rx = rx.clone();
            thread::Builder::new()
                .name(format!("package-worker-{n}"))
                .spawn(move || {
                    loop {
                        let job = rx.lock().unwrap().recv();
                        match job {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                })
                .expect("package worker");
        }
        tx
    });
    let _ = pool.send(Box::new(job));
}

#[cfg(test)]
#[derive(Default)]
struct PackageRenameControls {
    failures: Vec<(PathBuf, usize)>,
    pause: Option<(PathBuf, std::sync::mpsc::Receiver<()>)>,
}

#[cfg(test)]
thread_local! {
    static PACKAGE_RENAME_CONTROLS: std::cell::RefCell<PackageRenameControls> = const {
        std::cell::RefCell::new(PackageRenameControls {
            failures: Vec::new(),
            pause: None,
        })
    };
}

fn rename_package(source: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    {
        let controlled = PACKAGE_RENAME_CONTROLS.with(|controls| {
            let mut controls = controls.borrow_mut();
            if let Some(index) = controls
                .failures
                .iter()
                .position(|(path, _)| path == destination)
            {
                controls.failures[index].1 -= 1;
                let remaining = controls.failures[index].1;
                if remaining == 0 {
                    controls.failures.remove(index);
                }
                return Err(std::io::Error::other(format!(
                    "injected package rename failure to {}",
                    destination.display()
                )));
            }
            if controls
                .pause
                .as_ref()
                .is_some_and(|(path, _)| path == destination)
            {
                Ok(controls.pause.take().map(|(_, release)| release))
            } else {
                Ok(None)
            }
        });
        if let Some(release) = controlled? {
            let _ = release.recv();
        }
    }
    fs::rename(source, destination)
}

#[cfg(test)]
fn fail_package_renames_to(destination: &Path, count: usize) {
    if count == 0 {
        return;
    }
    PACKAGE_RENAME_CONTROLS.with(|controls| {
        controls
            .borrow_mut()
            .failures
            .push((destination.to_owned(), count));
    });
}

#[cfg(test)]
fn pause_package_rename_to_once(destination: &Path, release: std::sync::mpsc::Receiver<()>) {
    PACKAGE_RENAME_CONTROLS.with(|controls| {
        controls.borrow_mut().pause = Some((destination.to_owned(), release));
    });
}
fn build_client(https_only: bool) -> Result<Client, String> {
    Client::builder()
        .https_only(https_only)
        .user_agent(concat!("Xinghe-Launcher/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(crate::redirect_action))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| e.to_string())
}

fn client() -> Result<Client, String> {
    build_client(true)
}

#[cfg(test)]
fn test_client() -> Result<Client, String> {
    build_client(false)
}
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c.is_control() || "/\\:<>\"|?*".contains(c))
        && !name.ends_with([' ', '.'])
}
fn safe_url(url: &str, repo: &str) -> bool {
    if url.contains('\\') || url.contains("%") {
        return false;
    }
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    u.scheme() == "https"
        && u.host_str() == Some("github.com")
        && u.username().is_empty()
        && u.password().is_none()
        && u.port().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
        && u.path().starts_with(&format!("/{repo}/releases/download/"))
        && !url.split('/').any(|s| s == ".." || s == ".")
        && u.path_segments().is_some_and(|s| s.count() == 6)
}
pub fn select_asset<'a>(release: &'a Release, format: &str) -> Option<&'a Asset> {
    release.assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        let ext = if format == "msi" {
            ".msi"
        } else if format == "portable" || format == "zip" {
            ".zip"
        } else {
            return false;
        };
        safe_name(&a.name)
            && n.ends_with(ext)
            && ![
                "symbols", "debug", "arm", "aarch", "i686", "i386", "x86-32", "win32", "linux",
                "darwin", "macos", "osx", "freebsd",
            ]
            .iter()
            .any(|s| n.contains(s))
            && (n.contains("x64") || n.contains("x86_64") || n.contains("amd64"))
            && (ext == ".msi"
                || n.contains("windows")
                || n.contains("win-")
                || n.contains("win64")
                || n.contains("pc-windows"))
    })
}
pub fn fallback_package_format(format: &str) -> Option<&'static str> {
    match format {
        "msi" => Some("portable"),
        "portable" | "zip" => Some("msi"),
        _ => None,
    }
}

pub fn install_format(
    release: &Release,
    preferred: &str,
    installed_kind: Option<&str>,
) -> Option<String> {
    if let Some(kind) = installed_kind {
        return select_asset(release, kind).map(|_| kind.to_owned());
    }
    if select_asset(release, preferred).is_some() {
        return Some(preferred.to_owned());
    }
    fallback_package_format(preferred)
        .filter(|format| select_asset(release, format).is_some())
        .map(str::to_owned)
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}
fn parse_release(v: &Value, repo: &str, feed: bool) -> Result<Release, String> {
    let tag = text(v, if feed { "tag" } else { "tag_name" });
    if tag.is_empty() {
        return Err("Release has no tag".into());
    }
    if feed && v["prerelease"].as_bool().is_none() {
        return Err("Feed release has invalid prerelease metadata".into());
    }
    let assets = v["assets"]
        .as_array()
        .ok_or("Release has no assets")?
        .iter()
        .filter_map(|a| {
            let name = text(a, "name");
            let url = text(
                a,
                if feed {
                    "download_url"
                } else {
                    "browser_download_url"
                },
            );
            if !safe_name(&name) || !safe_url(&url, repo) {
                return None;
            }
            let sha256 = if feed {
                a["sha256"].as_str().map(str::to_owned)
            } else {
                a["digest"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("sha256:"))
                    .map(str::to_owned)
            };
            if sha256
                .as_ref()
                .is_some_and(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return None;
            }
            let size = a[if feed { "size_bytes" } else { "size" }]
                .as_u64()
                .unwrap_or(0);
            if size == 0 {
                return None;
            }
            Some(Asset {
                name,
                url,
                size,
                sha256,
            })
        })
        .collect();
    Ok(Release {
        tag,
        notes: text(v, if feed { "notes_markdown" } else { "body" }),
        published_at: text(v, "published_at"),
        url: text(v, "html_url"),
        prerelease: v["prerelease"].as_bool().unwrap_or(false),
        assets,
    })
}
fn history(c: &Client, a: &CatalogApp) -> Result<Vec<Release>, String> {
    let response = c
        .get(format!(
            "https://api.github.com/repos/{}/releases?per_page=30",
            a.repo
        ))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    let values: Vec<Value> = response.json().map_err(|e| e.to_string())?;
    Ok(values
        .iter()
        .filter(|v| v["draft"] != true)
        .filter_map(|v| parse_release(v, &a.repo, false).ok())
        .collect())
}
fn matches_track(r: &Release, s: &Settings, id: &str) -> bool {
    match s.tracks.get(id).map(String::as_str).unwrap_or("stable") {
        "pinned" => s.pinned.get(id) == Some(&r.tag),
        "nightly" => r.prerelease,
        "stable" => !r.prerelease,
        _ => s.prereleases || !r.prerelease,
    }
}
fn github_selected(c: &Client, a: &CatalogApp, s: &Settings) -> Result<Release, String> {
    if s.tracks.get(&a.id).is_some_and(|t| t == "pinned") {
        let tag = s
            .pinned
            .get(&a.id)
            .filter(|t| !t.is_empty())
            .ok_or("No pinned tag configured")?;
        let mut url = reqwest::Url::parse(&format!(
            "https://api.github.com/repos/{}/releases/tags/",
            a.repo
        ))
        .map_err(|e| e.to_string())?;
        url.path_segments_mut()
            .map_err(|_| "Invalid repository URL")?
            .pop_if_empty()
            .push(tag);
        let v: Value = c
            .get(url)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|e| e.to_string())?;
        let r = parse_release(&v, &a.repo, false)?;
        if v["draft"] == true || r.tag != *tag {
            return Err("Pinned release does not match requested tag".into());
        }
        return Ok(r);
    }
    history(c, a)?
        .into_iter()
        .find(|r| matches_track(r, s, &a.id))
        .ok_or("No release matches this track".into())
}
pub fn spawn_history(
    id: &str,
    capabilities: Capabilities,
    tx: Sender<Event>,
) -> Result<(), String> {
    capabilities.require_network()?;
    let id = id.to_owned();
    spawn(move || {
        let result = model::app(&id)
            .ok_or("Unknown application".into())
            .and_then(|a| client().and_then(|c| history(&c, &a)));
        let (releases, error) = match result {
            Ok(r) => (r, None),
            Err(e) => (vec![], Some(e)),
        };
        let _ = tx.send(Event::History {
            id,
            releases,
            error,
        });
    });
    Ok(())
}

fn spawn_check_inner(
    settings: Settings,
    capabilities: Capabilities,
    tx: Sender<Event>,
    generation: u64,
    catalog: Vec<CatalogApp>,
    select: impl Fn(&Client, &CatalogApp, &Settings) -> Result<Release, String> + Send + 'static,
) -> Result<(), String> {
    capabilities.require_network()?;
    if catalog.is_empty() {
        let _ = tx.send(Event::CheckFinished {
            generation,
            errors: vec![],
        });
        return Ok(());
    }
    spawn(move || {
        let mut errors = vec![];
        let c = match client() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Event::CheckFinished {
                    generation,
                    errors: vec![e],
                });
                return;
            }
        };
        for a in &catalog {
            let result = select(&c, a, &settings);
            let (release, error) = match result {
                Ok(r) => (Some(r), None),
                Err(e) => {
                    errors.push(format!("{}: {e}", a.name));
                    (None, Some(e))
                }
            };
            let _ = tx.send(Event::Release {
                generation,
                id: a.id.clone(),
                release,
                error,
            });
        }
        let _ = tx.send(Event::CheckFinished { generation, errors });
    });
    Ok(())
}

pub fn spawn_check(
    settings: Settings,
    capabilities: Capabilities,
    tx: Sender<Event>,
    generation: u64,
) -> Result<(), String> {
    spawn_check_inner(
        settings,
        capabilities,
        tx,
        generation,
        model::catalog().to_vec(),
        github_selected,
    )
}

fn exe_names(a: &CatalogApp) -> Vec<String> {
    vec![
        format!("{}.exe", a.id),
        format!("{}.exe", a.technical_name),
        format!("{}.exe", a.technical_name.replace(' ', "")),
    ]
}
fn find_exe(root: &Path, a: &CatalogApp) -> Option<PathBuf> {
    for dir in [root.to_path_buf(), root.join("bin")] {
        for name in exe_names(a) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}
fn icon_path(s: &str) -> Option<PathBuf> {
    let s = s.trim();
    let path = if let Some(s) = s.strip_prefix('"') {
        s.split_once('"')?.0
    } else {
        s.rsplit_once(',')
            .filter(|(_, index)| index.trim().parse::<i32>().is_ok())
            .map_or(s, |(path, _)| path)
    };
    let p = PathBuf::from(path.trim());
    if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) {
        Some(p)
    } else {
        None
    }
}
fn guid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && (1..37).all(|i| {
            if [9, 14, 19, 24].contains(&i) {
                b[i] == b'-'
            } else {
                b[i].is_ascii_hexdigit()
            }
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MsiRegistration {
    Present,
    Absent,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MsiRegistrationView {
    Present,
    Absent,
    MissingRoot,
    Incomplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegistryRoot<T> {
    Opened(T),
    Missing,
    Incomplete,
}

fn registry_root<T>(result: std::io::Result<T>) -> RegistryRoot<T> {
    match result {
        Ok(key) => RegistryRoot::Opened(key),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => RegistryRoot::Missing,
        Err(_) => RegistryRoot::Incomplete,
    }
}

fn msi_registration_from_views(
    views: impl IntoIterator<Item = MsiRegistrationView>,
) -> MsiRegistration {
    let mut incomplete = false;
    let mut present = false;
    for view in views {
        match view {
            MsiRegistrationView::Present => present = true,
            MsiRegistrationView::Absent | MsiRegistrationView::MissingRoot => {}
            MsiRegistrationView::Incomplete => incomplete = true,
        }
    }
    if present {
        MsiRegistration::Present
    } else if incomplete {
        MsiRegistration::Unknown
    } else {
        MsiRegistration::Absent
    }
}

fn confirm_pending_msi_removals(
    state: &State,
    registration: impl Fn(&str) -> MsiRegistration,
) -> (bool, BTreeSet<String>) {
    let mut complete = true;
    let mut confirmed = BTreeSet::new();
    for id in &state.pending_msi_removals {
        let Some(installed) = state.installed.get(id) else {
            complete = false;
            continue;
        };
        let Some(product_code) = installed.product_code.as_deref().filter(|s| guid(s)) else {
            complete = false;
            continue;
        };
        match registration(product_code) {
            MsiRegistration::Absent => {
                confirmed.insert(id.clone());
            }
            MsiRegistration::Present => {}
            MsiRegistration::Unknown => complete = false,
        }
    }
    (complete, confirmed)
}

#[cfg(windows)]
fn msi_registration(product_code: &str) -> MsiRegistration {
    use MsiRegistrationView::*;
    use winreg::{RegKey, enums::*};
    let mut views = Vec::with_capacity(4);
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for flags in [KEY_READ | KEY_WOW64_64KEY, KEY_READ | KEY_WOW64_32KEY] {
            let key = match registry_root(RegKey::predef(hive).open_subkey_with_flags(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
                flags,
            )) {
                RegistryRoot::Opened(key) => key,
                RegistryRoot::Missing => {
                    views.push(MissingRoot);
                    continue;
                }
                RegistryRoot::Incomplete => {
                    views.push(Incomplete);
                    continue;
                }
            };
            views.push(match key.open_subkey_with_flags(product_code, flags) {
                Ok(_) => Present,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Absent,
                Err(_) => Incomplete,
            });
        }
    }
    msi_registration_from_views(views)
}

#[cfg(not(windows))]
fn msi_registration(_product_code: &str) -> MsiRegistration {
    MsiRegistration::Unknown
}

fn discover_catalog_locked(
    state: &State,
    catalog: &[CatalogApp],
    include_system: bool,
) -> DiscoveryResult {
    discover_catalog_with_registration(state, catalog, include_system, msi_registration)
}

fn discover_catalog_with_registration(
    state: &State,
    catalog: &[CatalogApp],
    include_system: bool,
    registration: impl Fn(&str) -> MsiRegistration,
) -> DiscoveryResult {
    let is_catalog_app = |id: &str| catalog.iter().any(|app| app.id == id);
    let (mut registry_complete, confirmed_removed) =
        confirm_pending_msi_removals(state, registration);
    let mut found: BTreeMap<_, _> = state
        .installed
        .iter()
        .filter(|(id, i)| is_catalog_app(id) && i.exe.is_file())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    #[cfg(windows)]
    if include_system {
        use winreg::{RegKey, enums::*};
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for flags in [KEY_READ | KEY_WOW64_64KEY, KEY_READ | KEY_WOW64_32KEY] {
                let key = match registry_root(RegKey::predef(hive).open_subkey_with_flags(
                    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
                    flags,
                )) {
                    RegistryRoot::Opened(key) => key,
                    RegistryRoot::Missing => continue,
                    RegistryRoot::Incomplete => {
                        registry_complete = false;
                        continue;
                    }
                };
                for sub in key.enum_keys() {
                    let Ok(sub) = sub else {
                        registry_complete = false;
                        continue;
                    };
                    let Ok(k) = key.open_subkey_with_flags(&sub, flags) else {
                        registry_complete = false;
                        continue;
                    };
                    let name: String = match k.get_value("DisplayName") {
                        Ok(name) => name,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                        Err(_) => {
                            registry_complete = false;
                            continue;
                        }
                    };
                    for a in catalog {
                        let normalized = name.to_ascii_lowercase().replace(' ', "");
                        if !(normalized == a.technical_name.to_ascii_lowercase().replace(' ', "")
                            || normalized == a.id
                            || normalized.starts_with(&format!(
                                "{}(",
                                a.technical_name.to_ascii_lowercase()
                            )))
                        {
                            continue;
                        }
                        let location: String = match k.get_value("InstallLocation") {
                            Ok(location) => location,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                String::new()
                            }
                            Err(_) => {
                                registry_complete = false;
                                continue;
                            }
                        };
                        let icon: String = match k.get_value("DisplayIcon") {
                            Ok(icon) => icon,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                String::new()
                            }
                            Err(_) => {
                                registry_complete = false;
                                continue;
                            }
                        };
                        let exe = icon_path(&icon)
                            .filter(|p| {
                                p.is_file()
                                    && exe_names(a).iter().any(|n| {
                                        p.file_name().is_some_and(|f| {
                                            f.to_string_lossy().eq_ignore_ascii_case(n)
                                        })
                                    })
                            })
                            .or_else(|| find_exe(Path::new(&location), a));
                        if let Some(exe) = exe {
                            let root = exe.parent().unwrap_or(Path::new("")).to_owned();
                            let version = match k.get_value("DisplayVersion") {
                                Ok(version) => version,
                                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                    String::new()
                                }
                                Err(_) => {
                                    registry_complete = false;
                                    continue;
                                }
                            };
                            found.insert(
                                a.id.clone(),
                                Installed {
                                    version,
                                    exe,
                                    root,
                                    kind: if guid(&sub) { "msi" } else { "portable" }.into(),
                                    product_code: guid(&sub).then_some(sub.clone()),
                                    managed: false,
                                },
                            );
                        }
                    }
                }
            }
        }
    }
    let mut bases = vec![];
    if include_system {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(p) = std::env::var_os(var) {
                bases.push(PathBuf::from(p));
            }
        }
    }
    let mut recovery = Vec::new();
    for a in catalog {
        let mut recovery_bases = bases.clone();
        if include_system {
            recovery_bases.push(model::data_dir().join("apps"));
        }
        if let Some(installed) = state.installed.get(&a.id)
            && installed
                .root
                .file_name()
                .is_some_and(|name| name.to_str() == Some(a.id.as_str()))
            && let Some(parent) = installed.root.parent()
        {
            recovery_bases.push(parent.to_owned());
        }
        for base in recovery_bases {
            if base.join(format!(".{}-previous", a.id)).exists() {
                match recover_portable(&base, a) {
                    Ok(Some(quarantine)) => recovery.push(RecoveryNotice {
                        id: a.id.clone(),
                        preserved: vec![quarantine],
                        error: None,
                    }),
                    Ok(None) => {}
                    Err(error) => recovery.push(RecoveryNotice {
                        id: a.id.clone(),
                        preserved: Vec::new(),
                        error: Some(error),
                    }),
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = include_system;
    for (id, installed) in &state.installed {
        if state.pending_msi_removals.contains(id)
            || (is_catalog_app(id) && installed.exe.is_file())
        {
            found.insert(id.clone(), installed.clone());
        }
    }
    for a in catalog {
        if found.contains_key(&a.id) {
            continue;
        }
        for base in &bases {
            for folder in [a.id.as_str(), a.technical_name.as_str()] {
                let root = base.join(folder);
                if let Some(exe) = find_exe(&root, a) {
                    found.insert(
                        a.id.clone(),
                        Installed {
                            version: String::new(),
                            exe,
                            root,
                            kind: "portable".into(),
                            product_code: None,
                            managed: false,
                        },
                    );
                }
            }
        }
    }
    DiscoveryResult {
        installed: found,
        recovery,
        complete: registry_complete,
        confirmed_removed,
    }
}

#[cfg(test)]
fn discover_catalog_serialized<R>(
    state: &State,
    catalog: &[CatalogApp],
    include_system: bool,
    blocked: Option<Sender<()>>,
    acquired: Option<Sender<()>>,
    complete: impl FnOnce(DiscoveryResult) -> R,
) -> R {
    discover_catalog_serialized_with_registration(
        state,
        catalog,
        include_system,
        msi_registration,
        blocked,
        acquired,
        complete,
    )
}

fn discover_catalog_serialized_with_registration<R>(
    state: &State,
    catalog: &[CatalogApp],
    include_system: bool,
    registration: impl Fn(&str) -> MsiRegistration,
    blocked: Option<Sender<()>>,
    acquired: Option<Sender<()>>,
    complete: impl FnOnce(DiscoveryResult) -> R,
) -> R {
    let _mutation = match PACKAGE_MUTATION.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => {
            if let Some(blocked) = blocked {
                let _ = blocked.send(());
            }
            PACKAGE_MUTATION.lock().unwrap_or_else(|e| e.into_inner())
        }
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
    };
    if let Some(acquired) = acquired {
        let _ = acquired.send(());
    }
    complete(discover_catalog_with_registration(
        state,
        catalog,
        include_system,
        registration,
    ))
}

#[cfg(test)]
fn discover<R>(state: &State, complete: impl FnOnce(DiscoveryResult) -> R) -> R {
    discover_catalog_serialized(state, &model::catalog(), true, None, None, complete)
}

#[cfg(test)]
fn discover_catalog(state: &State, catalog: &[CatalogApp]) -> DiscoveryResult {
    discover_catalog_serialized(state, catalog, false, None, None, |result| result)
}

fn discovered_event(result: DiscoveryResult) -> Event {
    Event::Discovered {
        installed: result.installed,
        recovery: result.recovery,
        complete: result.complete,
        confirmed_removed: result.confirmed_removed,
    }
}

fn spawn_discover_inner(
    state: State,
    capabilities: Capabilities,
    tx: Sender<Event>,
    include_system: bool,
    registration: impl Fn(&str) -> MsiRegistration + Send + 'static,
) -> Result<(), String> {
    // Keep the mutation lock through recovery and the completion event send.
    capabilities.require_package_mutation()?;
    spawn(move || {
        discover_catalog_serialized_with_registration(
            &state,
            &model::catalog(),
            include_system,
            registration,
            None,
            None,
            |result| {
                let _ = tx.send(discovered_event(result));
            },
        );
    });
    Ok(())
}

pub fn spawn_discover(
    state: State,
    capabilities: Capabilities,
    tx: Sender<Event>,
) -> Result<(), String> {
    spawn_discover_inner(state, capabilities, tx, true, msi_registration)
}

#[cfg(test)]
fn spawn_discover_catalog(
    state: State,
    catalog: Vec<CatalogApp>,
    tx: Sender<Event>,
    blocked: Sender<()>,
    acquired: Sender<()>,
) {
    spawn(move || {
        discover_catalog_serialized(
            &state,
            &catalog,
            false,
            Some(blocked),
            Some(acquired),
            |result| {
                let _ = tx.send(discovered_event(result));
            },
        );
    });
}

pub fn launch(installed: &Installed, capabilities: Capabilities) -> Result<(), String> {
    capabilities.require_package_mutation()?;
    if !installed.exe.is_file()
        || !installed
            .exe
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
    {
        return Err("Installed executable does not exist".into());
    }
    std::process::Command::new(&installed.exe)
        .current_dir(
            installed
                .exe
                .parent()
                .ok_or("Missing executable directory")?,
        )
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
fn valid_sha256(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn require_sha256(asset: &Asset) -> Result<&str, String> {
    asset
        .sha256
        .as_deref()
        .filter(|digest| valid_sha256(digest))
        .ok_or_else(|| "Package metadata must include a valid SHA256 digest.".into())
}

fn checksum_from_text(text: &str, asset_name: &str, checksum_name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next().map(|name| name.trim_start_matches('*'));
        if file == Some(asset_name)
            || file.is_none() && checksum_name == format!("{asset_name}.sha256")
        {
            Some(hash.to_owned())
        } else {
            None
        }
    })
}

fn resolve_package_checksum(
    client: &Client,
    release: &Release,
    asset: &Asset,
    repo: &str,
) -> Result<String, String> {
    if let Some(digest) = &asset.sha256 {
        if valid_sha256(digest) {
            return Ok(digest.clone());
        }
        return Err("Package metadata must include a valid SHA256 digest.".into());
    }
    let checksum_name = format!("{}.sha256", asset.name);
    let sidecar = release
        .assets
        .iter()
        .find(|asset| {
            asset.name == checksum_name
                || asset.name.eq_ignore_ascii_case("SHA256SUMS")
                || asset.name.eq_ignore_ascii_case("SHA256SUMS.txt")
        })
        .ok_or_else(|| String::from("Package metadata must include a valid SHA256 digest."))?;
    if !safe_url(&sidecar.url, repo) {
        return Err("Unsafe checksum URL".into());
    }
    let response = client
        .get(&sidecar.url)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| error.to_string())?;
    let mut text = String::new();
    response
        .take(1024 * 1024)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    checksum_from_text(&text, &asset.name, &sidecar.name)
        .filter(|digest| valid_sha256(digest))
        .ok_or_else(|| {
            "Checksum file does not contain a valid SHA256 digest for this package.".into()
        })
}

fn package_cache_key(asset: &Asset, checksum: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(asset.url.as_bytes());
    hash.update([0]);
    hash.update(checksum.as_bytes());
    hash.update([0]);
    hash.update(asset.size.to_le_bytes());
    format!("{:x}", hash.finalize())
}

fn verify_hash(path: &Path, expected: &str) -> Result<(), String> {
    if !valid_sha256(expected) {
        return Err("Invalid SHA256 metadata".into());
    }
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err("SHA256 mismatch; package was not installed".into())
    }
}
/// Downloads a GitHub release asset synchronously, retaining partial bytes on cancellation.
/// The caller must validate that the URL belongs to its configured repository.
pub fn download_asset(
    asset: &Asset,
    destination: &Path,
    control: &TransferControl,
    progress: impl Fn(u64, u64),
) -> Result<(), String> {
    let expected = require_sha256(asset)?;
    let u = reqwest::Url::parse(&asset.url).map_err(|e| e.to_string())?;
    let segments: Vec<_> = u.path_segments().ok_or("Invalid asset URL")?.collect();
    if segments.len() != 6
        || !safe_name(&asset.name)
        || !safe_url(&asset.url, &format!("{}/{}", segments[0], segments[1]))
    {
        return Err("Expected a safe GitHub release asset URL".into());
    }
    transfer(
        &client()?,
        &asset.url,
        destination,
        asset.size,
        control,
        progress,
    )?;
    if let Err(error) = verify_hash(destination, expected) {
        let _ = fs::remove_file(destination);
        return Err(error);
    }
    Ok(())
}
fn parse_content_range(header: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = header.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end: u64 = end.parse().ok()?;
    let total: u64 = total.parse().ok()?;
    (start <= end && end < total).then_some((start, end, total))
}
fn transfer(
    c: &Client,
    url: &str,
    path: &Path,
    size: u64,
    control: &TransferControl,
    mut progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let mut retries = 0;
    let mut no_progress = 0;
    loop {
        if control.cancelled.load(Ordering::Relaxed) {
            return Err("Download cancelled; partial file retained".into());
        }
        while control.paused.load(Ordering::Relaxed) {
            if control.cancelled.load(Ordering::Relaxed) {
                return Err("Download cancelled; partial file retained".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
        let offset = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size > 0 && offset == size {
            return Ok(());
        }
        let mut request = c.get(url);
        if offset > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={offset}-"));
        }
        let mut response = request
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?;
        let (append, range_total, range_end) =
            if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                let (start, end, total) = response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range)
                    .ok_or("Invalid Content-Range")?;
                if start != offset {
                    return Err("Server resumed at an incorrect offset".into());
                }
                if size > 0 && total != size {
                    return Err("Content-Range total differs from expected asset size".into());
                }
                (true, Some(total), Some(end))
            } else if response.status() == reqwest::StatusCode::OK {
                (false, response.content_length(), None)
            } else {
                return Err(format!("Unexpected download status: {}", response.status()));
            };
        let mut done = if append { offset } else { 0 };
        let total = if size > 0 { Some(size) } else { range_total };
        let expected_chunk = range_end
            .map(|end| end - offset + 1)
            .or_else(|| response.content_length());
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(path)
            .map_err(|e| e.to_string())?;
        let mut buf = [0u8; 65536];
        let mut interrupted = false;
        loop {
            if control.cancelled.load(Ordering::Relaxed) {
                file.sync_all().map_err(|e| e.to_string())?;
                return Err("Download cancelled; partial file retained".into());
            }
            if control.paused.load(Ordering::Relaxed) {
                interrupted = true;
                break;
            }
            match response.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    done += n as u64;
                    if size > 0 && done > size {
                        return Err("Download exceeds expected length".into());
                    }
                    file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                    progress(done, total.unwrap_or(0));
                }
                Err(e) => {
                    retries += 1;
                    if retries > 3 {
                        return Err(e.to_string());
                    }
                    interrupted = true;
                    break;
                }
            }
        }
        file.sync_all().map_err(|e| e.to_string())?;
        if interrupted {
            continue;
        }
        let received = done - if append { offset } else { 0 };
        if expected_chunk.is_some_and(|n| received != n) {
            return Err(format!(
                "Incomplete response body: {received}/{} bytes",
                expected_chunk.unwrap()
            ));
        }
        if !append && size > 0 && done < size {
            no_progress += 1;
            if no_progress > 3 {
                return Err("Download made no progress after repeated responses".into());
            }
        } else {
            no_progress = 0;
        }
        if let Some(total) = total {
            if done < total {
                continue;
            }
            if done != total {
                return Err(format!(
                    "Download exceeds expected length: {done}/{total} bytes"
                ));
            }
        } else if expected_chunk.is_none() {
            return Err(
                "Cannot verify download length: server omitted Content-Length and Content-Range"
                    .into(),
            );
        }
        return Ok(());
    }
}
const MAX_EXPANDED_BYTES: u64 = 20 * 1024 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 100_000;
const MAX_ZIP_METADATA_BYTES: u64 = 64 * 1024 * 1024;
const ZIP_EOCD_SEARCH_TAIL: usize = 22 + u16::MAX as usize;
const ZIP_CENTRAL_HEADER_SIZE: u64 = 46;
const ZIP64_EOCD_FIXED_SIZE: u64 = 56;
const ZIP64_EOCD_FIXED_RECORD_SIZE: u64 = 44;
const ZIP64_SCAN_BUFFER_SIZE: usize = 8192;
const ZIP_EOCD_INITIAL_SCAN_WINDOW: u64 = 2048;

#[derive(Clone, Copy, Debug)]
struct ZipDirectoryEnd {
    entries_on_disk: u64,
    entries: u64,
    central_size: u64,
    central_offset: u64,
    position: u64,
}

#[derive(Debug)]
struct ZipValidation {
    archive_offset: u64,
    metadata_start: u64,
}

#[derive(Debug)]
struct ZipPreflight {
    archive_offset: u64,
    expected_construction_offset: u64,
    footer_end: u64,
    scan_floor: u64,
}

struct BoundedZipReader<R> {
    inner: R,
    scan_floor: u64,
    footer_end: u64,
    construction_complete: Arc<AtomicBool>,
}

impl<R> BoundedZipReader<R> {
    fn new(inner: R, scan_floor: u64, footer_end: u64) -> (Self, Arc<AtomicBool>) {
        let construction_complete = Arc::new(AtomicBool::new(false));
        (
            Self {
                inner,
                scan_floor,
                footer_end,
                construction_complete: Arc::clone(&construction_complete),
            },
            construction_complete,
        )
    }

    fn validate_position(&self, position: u64) -> std::io::Result<()> {
        if position > self.footer_end {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "ZIP reader position exceeds validated footer",
            ));
        }
        if !self.construction_complete.load(Ordering::Acquire) && position < self.scan_floor {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "ZIP reader position precedes validated metadata floor",
            ));
        }
        Ok(())
    }
}

impl<R: Read + Seek> Read for BoundedZipReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let position = self.inner.stream_position()?;
        self.validate_position(position)?;
        let length = u64::try_from(buffer.len()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "ZIP read is too large")
        })?;
        if position
            .checked_add(length)
            .is_none_or(|end| end > self.footer_end)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "ZIP read crosses validated footer",
            ));
        }
        self.inner.read(buffer)
    }
}

impl<R: Read + Seek> Seek for BoundedZipReader<R> {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.inner.stream_position()?.checked_add_signed(offset),
            SeekFrom::End(offset) => self.footer_end.checked_add_signed(offset),
        }
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid ZIP seek offset")
        })?;
        self.validate_position(target)?;
        self.inner.seek(SeekFrom::Start(target))?;
        Ok(target)
    }
}

fn zip_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(
        bytes[offset..offset + 2]
            .try_into()
            .expect("fixed ZIP field"),
    )
}

fn zip_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("fixed ZIP field"),
    )
}

fn zip_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("fixed ZIP field"),
    )
}

fn read_zip_at(file: &mut File, offset: u64, buffer: &mut [u8]) -> Result<(), String> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Could not seek ZIP metadata: {e}"))?;
    file.read_exact(buffer)
        .map_err(|e| format!("Could not read ZIP metadata: {e}"))
}

fn validate_zip_directory(
    file: &mut File,
    directory: &ZipDirectoryEnd,
    max_entries: usize,
    max_metadata_bytes: u64,
) -> Result<ZipValidation, String> {
    if directory.entries_on_disk != directory.entries {
        return Err("ZIP entry counts do not match".into());
    }
    if directory.entries > max_entries as u64 {
        return Err("Archive exceeds entry limit".into());
    }
    if directory.central_size > max_metadata_bytes {
        return Err("Archive exceeds metadata limit".into());
    }
    let minimum_size = directory
        .entries
        .checked_mul(ZIP_CENTRAL_HEADER_SIZE)
        .ok_or("Archive exceeds metadata limit")?;
    if minimum_size > directory.central_size {
        return Err("ZIP central directory is too small for its entry count".into());
    }
    let central_start = directory
        .position
        .checked_sub(directory.central_size)
        .ok_or("Invalid ZIP central-directory size or offset")?;
    let archive_offset = central_start
        .checked_sub(directory.central_offset)
        .ok_or("Invalid ZIP central-directory offset")?;

    file.seek(SeekFrom::Start(central_start))
        .map_err(|e| format!("Could not seek ZIP central directory: {e}"))?;
    let mut position = central_start;
    let mut actual_metadata = 0u64;
    for _ in 0..directory.entries {
        let remaining = directory
            .position
            .checked_sub(position)
            .ok_or("Invalid ZIP central-directory boundary")?;
        if remaining < ZIP_CENTRAL_HEADER_SIZE {
            return Err("Central directory header exceeds declared boundary".into());
        }
        let mut header = [0u8; ZIP_CENTRAL_HEADER_SIZE as usize];
        file.read_exact(&mut header)
            .map_err(|e| format!("Could not read ZIP central directory: {e}"))?;
        if &header[..4] != b"PK\x01\x02" {
            return Err("Invalid central directory header signature".into());
        }
        if zip_u16(&header, 34) != 0 {
            return Err("Multi-disk ZIP entries are not supported".into());
        }
        let variable_size = u64::from(zip_u16(&header, 28))
            + u64::from(zip_u16(&header, 30))
            + u64::from(zip_u16(&header, 32));
        let header_size = ZIP_CENTRAL_HEADER_SIZE
            .checked_add(variable_size)
            .ok_or("Archive exceeds metadata limit")?;
        if header_size > remaining {
            return Err("Central directory header exceeds declared boundary".into());
        }
        actual_metadata = actual_metadata
            .checked_add(header_size)
            .ok_or("Archive exceeds metadata limit")?;
        if actual_metadata > max_metadata_bytes {
            return Err("Archive exceeds metadata limit".into());
        }

        let local_offset = zip_u32(&header, 42);
        if local_offset != u32::MAX {
            let local_start = archive_offset
                .checked_add(u64::from(local_offset))
                .ok_or("Invalid local file header offset")?;
            if local_start
                .checked_add(30)
                .is_none_or(|end| end > central_start)
            {
                return Err("Invalid local file header offset".into());
            }
        }
        position = position
            .checked_add(header_size)
            .ok_or("Invalid ZIP central-directory boundary")?;
        if variable_size > 0 {
            let skip = i64::try_from(variable_size)
                .map_err(|_| "Invalid ZIP central-directory field length")?;
            file.seek(SeekFrom::Current(skip))
                .map_err(|e| format!("Could not seek ZIP central directory: {e}"))?;
        }
    }
    Ok(ZipValidation {
        archive_offset,
        metadata_start: central_start,
    })
}

fn parse_zip64_directory(
    file: &mut File,
    position: u64,
    locator_position: u64,
    max_metadata_bytes: u64,
) -> Result<ZipDirectoryEnd, String> {
    if position
        .checked_add(ZIP64_EOCD_FIXED_SIZE)
        .is_none_or(|end| end > locator_position)
    {
        return Err("Invalid ZIP64 end-of-central-directory offset".into());
    }
    let mut record = [0u8; ZIP64_EOCD_FIXED_SIZE as usize];
    read_zip_at(file, position, &mut record)?;
    if &record[..4] != b"PK\x06\x06" {
        return Err("Invalid ZIP64 end-of-central-directory signature".into());
    }
    let record_size = zip_u64(&record, 4);
    let extensible_size = record_size
        .checked_sub(ZIP64_EOCD_FIXED_RECORD_SIZE)
        .ok_or("Invalid ZIP64 end-of-central-directory size")?;
    if extensible_size > max_metadata_bytes {
        return Err("Archive exceeds metadata limit".into());
    }
    let record_end = record_size
        .checked_add(12)
        .and_then(|size| position.checked_add(size))
        .ok_or("Invalid ZIP64 end-of-central-directory size")?;
    if record_end != locator_position {
        return Err("Invalid ZIP64 end-of-central-directory length".into());
    }
    if zip_u32(&record, 16) != 0 || zip_u32(&record, 20) != 0 {
        return Err("Multi-disk ZIP archives are not supported".into());
    }
    Ok(ZipDirectoryEnd {
        entries_on_disk: zip_u64(&record, 24),
        entries: zip_u64(&record, 32),
        central_size: zip_u64(&record, 40),
        central_offset: zip_u64(&record, 48),
        position,
    })
}

fn validate_zip64_directory_candidates(
    file: &mut File,
    standard: &ZipDirectoryEnd,
    locator_position: u64,
    locator_offset: u64,
    max_entries: usize,
    max_metadata_bytes: u64,
) -> Result<ZipValidation, String> {
    let search_size = ZIP64_EOCD_FIXED_SIZE
        .checked_add(max_metadata_bytes)
        .ok_or("Archive exceeds metadata limit")?;
    let search_start = locator_position.saturating_sub(search_size);
    let mut scan_end = locator_position;
    let mut buffer = [0u8; ZIP64_SCAN_BUFFER_SIZE];
    let mut candidate = None;
    let matches_standard =
        |standard: u64, zip64: u64, sentinel: u64| standard == sentinel || standard == zip64;

    while scan_end > search_start {
        let chunk_start = scan_end
            .saturating_sub(ZIP64_SCAN_BUFFER_SIZE as u64)
            .max(search_start);
        let chunk_len = usize::try_from(scan_end - chunk_start)
            .map_err(|_| "ZIP64 search window is too large")?;
        read_zip_at(file, chunk_start, &mut buffer[..chunk_len])?;

        if chunk_len >= 4 {
            for index in (0..=chunk_len - 4).rev() {
                let position = chunk_start
                    .checked_add(index as u64)
                    .ok_or("Invalid ZIP64 scan boundary")?;
                if &buffer[index..index + 4] != b"PK\x06\x06" {
                    continue;
                }
                if candidate.is_some() {
                    return Err("Ambiguous ZIP64 EOCD candidates".into());
                }
                candidate = Some(position);
            }
        }

        if chunk_start == search_start {
            break;
        }
        // Retain three bytes so a signature spanning two chunks is not missed.
        scan_end = chunk_start
            .checked_add(3)
            .ok_or("Invalid ZIP64 scan boundary")?;
    }

    let Some(position) = candidate else {
        // A non-SFX locator points directly at its record. Probe that fixed header
        // even when an oversized record starts just beyond the bounded scan window,
        // so the caller receives the metadata-limit error rather than a generic one.
        // This probe is diagnostic only and can never accept a record.
        if locator_offset < search_start
            && let Err(error) =
                parse_zip64_directory(file, locator_offset, locator_position, max_metadata_bytes)
        {
            return Err(error);
        }
        return Err("Invalid ZIP64 end-of-central-directory record".into());
    };

    let directory = parse_zip64_directory(file, position, locator_position, max_metadata_bytes)?;
    if !matches_standard(
        standard.entries_on_disk,
        directory.entries_on_disk,
        u64::from(u16::MAX),
    ) || !matches_standard(standard.entries, directory.entries, u64::from(u16::MAX))
        || !matches_standard(
            standard.central_size,
            directory.central_size,
            u64::from(u32::MAX),
        )
        || !matches_standard(
            standard.central_offset,
            directory.central_offset,
            u64::from(u32::MAX),
        )
    {
        return Err("ZIP64 metadata does not match standard EOCD".into());
    }
    let validation = validate_zip_directory(file, &directory, max_entries, max_metadata_bytes)?;
    let expected_position = validation
        .archive_offset
        .checked_add(locator_offset)
        .ok_or("Invalid ZIP64 locator offset")?;
    if expected_position != position {
        return Err("Invalid ZIP64 locator offset".into());
    }
    Ok(validation)
}

fn validate_unique_eocd(
    file: &mut File,
    accepted_position: u64,
    scan_floor: u64,
    footer_end: u64,
) -> Result<(), String> {
    let mut scan_end = footer_end;
    let mut buffer = [0u8; ZIP64_SCAN_BUFFER_SIZE];
    while scan_end > scan_floor {
        let chunk_start = scan_end
            .saturating_sub(ZIP64_SCAN_BUFFER_SIZE as u64)
            .max(scan_floor);
        let chunk_len = usize::try_from(scan_end - chunk_start)
            .map_err(|_| "ZIP EOCD search window is too large")?;
        read_zip_at(file, chunk_start, &mut buffer[..chunk_len])?;
        if chunk_len >= 4 {
            for index in (0..=chunk_len - 4).rev() {
                let position = chunk_start
                    .checked_add(index as u64)
                    .ok_or("Invalid ZIP EOCD scan boundary")?;
                if position != accepted_position && &buffer[index..index + 4] == b"PK\x05\x06" {
                    return Err("Ambiguous ZIP EOCD candidates".into());
                }
            }
        }
        if chunk_start == scan_floor {
            break;
        }
        // Retain three bytes so a signature spanning two chunks is not missed.
        scan_end = chunk_start
            .checked_add(3)
            .ok_or("Invalid ZIP EOCD scan boundary")?;
    }
    Ok(())
}

fn validate_zip_eocd_candidate(
    file: &mut File,
    eocd: &[u8; 22],
    position: u64,
    file_len: u64,
    max_entries: usize,
    max_metadata_bytes: u64,
) -> Result<ZipPreflight, String> {
    let footer_end = position
        .checked_add(22)
        .and_then(|end| end.checked_add(u64::from(zip_u16(eocd, 20))))
        .ok_or("Invalid EOCD comment length")?;
    if footer_end > file_len {
        return Err("Invalid EOCD comment length".into());
    }
    if zip_u16(eocd, 4) != 0 || zip_u16(eocd, 6) != 0 {
        return Err("Multi-disk ZIP archives are not supported".into());
    }
    let standard = ZipDirectoryEnd {
        entries_on_disk: u64::from(zip_u16(eocd, 8)),
        entries: u64::from(zip_u16(eocd, 10)),
        central_size: u64::from(zip_u32(eocd, 12)),
        central_offset: u64::from(zip_u32(eocd, 16)),
        position,
    };
    let dependency_requires_zip64 =
        standard.entries == u64::from(u16::MAX) || standard.central_offset == u64::from(u32::MAX);
    if (standard.entries_on_disk == u64::from(u16::MAX)
        || standard.central_size == u64::from(u32::MAX))
        && !dependency_requires_zip64
    {
        return Err("Unsupported partial ZIP64 sentinel".into());
    }

    let validation = if dependency_requires_zip64 {
        let locator_position = position
            .checked_sub(20)
            .ok_or("Invalid or missing ZIP64 locator")?;
        let mut locator = [0u8; 20];
        read_zip_at(file, locator_position, &mut locator)?;
        if &locator[..4] != b"PK\x06\x07" {
            return Err("Invalid or missing ZIP64 locator".into());
        }
        if zip_u32(&locator, 4) != 0 || zip_u32(&locator, 16) != 1 {
            return Err("Multi-disk ZIP archives are not supported".into());
        }
        let locator_offset = zip_u64(&locator, 8);
        if locator_offset >= locator_position {
            return Err("Invalid ZIP64 locator offset".into());
        }
        validate_zip64_directory_candidates(
            file,
            &standard,
            locator_position,
            locator_offset,
            max_entries,
            max_metadata_bytes,
        )?
    } else {
        validate_zip_directory(file, &standard, max_entries, max_metadata_bytes)?
    };
    let expected_construction_offset = if dependency_requires_zip64 || standard.entries != 0 {
        validation.archive_offset
    } else {
        // Match zip 2.6.1's empty ZIP32 shortcut, which ignores central_size.
        position
            .checked_sub(standard.central_offset)
            .ok_or("Invalid ZIP central-directory offset")?
    };
    let scan_floor = validation
        .metadata_start
        .min(footer_end.saturating_sub(ZIP_EOCD_INITIAL_SCAN_WINDOW));
    validate_unique_eocd(file, position, scan_floor, footer_end)?;
    Ok(ZipPreflight {
        archive_offset: validation.archive_offset,
        expected_construction_offset,
        footer_end,
        scan_floor,
    })
}

/// Validates attacker-controlled ZIP metadata before `ZipArchive` can allocate from it.
fn preflight_zip_metadata(
    file: &mut File,
    max_entries: usize,
    max_metadata_bytes: u64,
) -> Result<ZipPreflight, String> {
    let file_len = file
        .seek(SeekFrom::End(0))
        .map_err(|e| format!("Could not seek ZIP end: {e}"))?;
    let tail_len = usize::try_from(file_len.min(ZIP_EOCD_SEARCH_TAIL as u64))
        .map_err(|_| "ZIP end-of-directory search window is too large")?;
    let tail_start = file_len - tail_len as u64;
    let mut tail = [0u8; ZIP_EOCD_SEARCH_TAIL];
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|e| format!("Could not seek ZIP end-of-directory records: {e}"))?;
    file.read_exact(&mut tail[..tail_len])
        .map_err(|e| format!("Could not read ZIP end-of-directory records: {e}"))?;

    let mut last_error = None;
    for (index, signature) in tail[..tail_len].windows(4).enumerate().rev() {
        if signature != b"PK\x05\x06" || tail_len - index < 22 {
            continue;
        }
        let mut eocd = [0u8; 22];
        eocd.copy_from_slice(&tail[index..index + 22]);
        let position = tail_start + index as u64;
        match validate_zip_eocd_candidate(
            file,
            &eocd,
            position,
            file_len,
            max_entries,
            max_metadata_bytes,
        ) {
            Ok(preflight) => return Ok(preflight),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| "Could not find a valid ZIP EOCD".into()))
}

fn extract_zip(path: &Path, dest: &Path) -> Result<(), String> {
    extract_zip_with_limits(path, dest, MAX_ZIP_ENTRIES, MAX_EXPANDED_BYTES)
}
fn extract_zip_with_limits(
    path: &Path,
    dest: &Path,
    max_entries: usize,
    max_bytes: u64,
) -> Result<(), String> {
    extract_zip_with_limits_and_metadata(path, dest, max_entries, max_bytes, MAX_ZIP_METADATA_BYTES)
}

#[cfg(test)]
fn extract_zip_with_metadata_limit(
    path: &Path,
    dest: &Path,
    max_entries: usize,
    max_bytes: u64,
    max_metadata_bytes: u64,
) -> Result<(), String> {
    extract_zip_with_limits_and_metadata(path, dest, max_entries, max_bytes, max_metadata_bytes)
}

fn extract_zip_with_limits_and_metadata(
    path: &Path,
    dest: &Path,
    max_entries: usize,
    max_bytes: u64,
    max_metadata_bytes: u64,
) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let preflight = preflight_zip_metadata(&mut file, max_entries, max_metadata_bytes)?;
    let (reader, construction_complete) =
        BoundedZipReader::new(file, preflight.scan_floor, preflight.footer_end);
    let config = zip::read::Config {
        archive_offset: zip::read::ArchiveOffset::Known(preflight.archive_offset),
    };
    let mut zip = zip::ZipArchive::with_config(config, reader).map_err(|e| e.to_string())?;
    construction_complete.store(true, Ordering::Release);
    if zip.offset() != preflight.expected_construction_offset {
        return Err("ZIP archive offset changed during construction".into());
    }
    if zip.len() > max_entries {
        return Err("Archive exceeds entry limit".into());
    }
    let mut declared_bytes = 0u64;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| e.to_string())?;
        declared_bytes = declared_bytes
            .checked_add(entry.size())
            .ok_or("Archive too large")?;
        if declared_bytes > max_bytes {
            return Err("Archive exceeds extraction limit".into());
        }
    }
    let mut actual_bytes = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name();
        let archive_path = name.strip_suffix('/').unwrap_or(name);
        if archive_path.is_empty()
            || name.contains('\\')
            || validate_manifest_path(archive_path).is_err()
            || entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
        {
            return Err("Unsafe archive path or symlink".into());
        }
        let relative = entry
            .enclosed_name()
            .ok_or("Archive path escapes destination")?
            .to_owned();
        let target = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(target).map_err(|e| e.to_string())?;
        } else {
            fs::create_dir_all(target.parent().ok_or("Invalid archive path")?)
                .map_err(|e| e.to_string())?;
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)
                .map_err(|e| e.to_string())?;
            let remaining = max_bytes
                .checked_sub(actual_bytes)
                .ok_or("Archive too large")?;
            let written = std::io::copy(&mut entry.by_ref().take(remaining), &mut out)
                .map_err(|e| e.to_string())?;
            actual_bytes = actual_bytes
                .checked_add(written)
                .ok_or("Archive too large")?;
            // Never write the probe byte. It detects understated sizes and
            // forces EOF/CRC validation when the output budget is exhausted.
            let mut extra = [0u8; 1];
            if entry.read(&mut extra).map_err(|e| e.to_string())? != 0 {
                return Err("Archive exceeds extraction limit".into());
            }
            out.sync_all().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
const MARKER: &str = ".xinghe-package.json";
const OWNER: &str = "xinghe-launcher";
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_MANIFEST_PATHS: usize = 100_000;
const MAX_MANIFEST_PATH_UTF16: usize = 32_767;
const MAX_MANIFEST_PATH_SEGMENTS: usize = 255;
const MAX_MANIFEST_SEGMENT_UTF16: usize = 255;

#[derive(Debug)]
enum PackageManifest {
    Legacy,
    Managed(ManagedManifest),
}

#[derive(Debug)]
struct ManagedManifest {
    files: BTreeSet<String>,
    dirs: BTreeSet<String>,
    file_keys: BTreeSet<PathKey>,
    dir_keys: BTreeSet<PathKey>,
}

impl ManagedManifest {
    fn from_paths(files: Vec<String>, dirs: Vec<String>) -> Result<Self, String> {
        if files.len().saturating_add(dirs.len()) > MAX_MANIFEST_PATHS {
            return Err("Package manifest exceeds the path count limit".into());
        }
        let mut file_set = BTreeSet::new();
        let mut dir_set = BTreeSet::new();
        let mut file_keys = BTreeSet::new();
        let mut dir_keys = BTreeSet::new();
        let mut all_keys = BTreeSet::new();
        for path in files {
            validate_manifest_path(&path)?;
            if !all_keys.insert(path_key(&path)) {
                return Err("Package manifest contains a duplicate path".into());
            }
            file_keys.insert(path_key(&path));
            file_set.insert(path);
        }
        for path in dirs {
            validate_manifest_path(&path)?;
            if !all_keys.insert(path_key(&path)) {
                return Err("Package manifest contains a duplicate path".into());
            }
            dir_keys.insert(path_key(&path));
            dir_set.insert(path);
        }
        if dir_keys.contains(&path_key(MARKER)) {
            return Err("Package ownership marker cannot be a directory".into());
        }
        if !file_keys.contains(&path_key(MARKER)) {
            return Err("Package manifest v2 must manage its ownership marker".into());
        }
        for file in &file_keys {
            let prefix = file.descendant_prefix();
            if all_keys
                .range((
                    std::ops::Bound::Included(prefix),
                    std::ops::Bound::Unbounded,
                ))
                .next()
                .is_some_and(|next| next.is_descendant_of(file))
            {
                return Err("Package manifest has a file/directory path conflict".into());
            }
        }
        Ok(Self {
            files: file_set,
            dirs: dir_set,
            file_keys,
            dir_keys,
        })
    }

    fn manages_file(&self, path: &str) -> bool {
        self.file_keys.contains(&path_key(path))
    }

    fn manages_dir(&self, path: &str) -> bool {
        self.dir_keys.contains(&path_key(path))
    }

    fn has_file_ancestor(&self, path: &str) -> bool {
        let mut ancestor = path.rfind('/');
        while let Some(end) = ancestor {
            if self.file_keys.contains(&path_key(&path[..end])) {
                return true;
            }
            ancestor = path[..end].rfind('/');
        }
        false
    }

    fn has_descendant(&self, path: &str) -> bool {
        let key = path_key(path);
        let prefix = key.descendant_prefix();
        [&self.file_keys, &self.dir_keys].into_iter().any(|paths| {
            paths
                .range((
                    std::ops::Bound::Included(prefix.clone()),
                    std::ops::Bound::Unbounded,
                ))
                .next()
                .is_some_and(|next| next.is_descendant_of(&key))
        })
    }

    fn value(&self, id: &str, version: &str) -> Value {
        serde_json::json!({
            "id": id,
            "owner": OWNER,
            "version": version,
            "manifest_version": 2,
            "files": self.files,
            "dirs": self.dirs,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredManifestV2 {
    id: String,
    owner: String,
    version: String,
    manifest_version: u64,
    files: Vec<String>,
    dirs: Vec<String>,
}

#[derive(Deserialize)]
struct StoredLegacyManifest {
    id: String,
    owner: String,
    #[serde(flatten)]
    _extra: BTreeMap<String, Value>,
}

fn is_symlink_or_reparse_point(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn open_file_no_follow(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
        .open(path)
        .map_err(|e| format!("Could not open {}: {e}", path.display()))
}

fn safe_manifest_segment(segment: &str) -> bool {
    if !safe_name(segment) {
        return false;
    }
    #[cfg(windows)]
    {
        let stem = segment
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        !matches!(
            stem.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "COM¹"
                | "COM²"
                | "COM³"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
                | "LPT¹"
                | "LPT²"
                | "LPT³"
        )
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn validate_manifest_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.contains(['\\', ':', '\0']) || Path::new(path).is_absolute() {
        return Err(format!("Unsafe package manifest path: {path:?}"));
    }
    if path.encode_utf16().count() > MAX_MANIFEST_PATH_UTF16 {
        return Err(format!(
            "Package manifest path exceeds {MAX_MANIFEST_PATH_UTF16} UTF-16 code units"
        ));
    }
    let segments: Vec<_> = path.split('/').collect();
    if segments.len() > MAX_MANIFEST_PATH_SEGMENTS {
        return Err(format!(
            "Package manifest path exceeds {MAX_MANIFEST_PATH_SEGMENTS} segments"
        ));
    }
    if segments
        .iter()
        .any(|segment| segment.encode_utf16().count() > MAX_MANIFEST_SEGMENT_UTF16)
    {
        return Err(format!(
            "Package manifest path segment exceeds {MAX_MANIFEST_SEGMENT_UTF16} UTF-16 code units"
        ));
    }
    if !segments
        .iter()
        .all(|segment| safe_manifest_segment(segment))
    {
        return Err(format!("Unsafe package manifest path: {path:?}"));
    }
    Ok(())
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CompareStringOrdinal(
        left: *const u16,
        left_len: i32,
        right: *const u16,
        right_len: i32,
        ignore_case: i32,
    ) -> i32;
}

#[cfg(windows)]
fn compare_windows_units(left: &[u16], right: &[u16]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if left.is_empty() || right.is_empty() {
        return left.len().cmp(&right.len());
    }
    // Manifest paths are bounded to 32,767 UTF-16 units, so both lengths fit i32.
    let result = unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        )
    };
    match result {
        1 => Ordering::Less,
        2 => Ordering::Equal,
        3 => Ordering::Greater,
        _ => left.cmp(right),
    }
}

#[derive(Debug, Clone)]
struct PathKey {
    #[cfg(windows)]
    units: Vec<u16>,
    #[cfg(not(windows))]
    value: String,
}

impl PathKey {
    fn new(path: &str) -> Self {
        #[cfg(windows)]
        {
            Self {
                units: path.encode_utf16().collect(),
            }
        }
        #[cfg(not(windows))]
        {
            Self {
                value: path.to_owned(),
            }
        }
    }

    fn descendant_prefix(&self) -> Self {
        #[cfg(windows)]
        {
            let mut units = self.units.clone();
            units.push(b'/' as u16);
            Self { units }
        }
        #[cfg(not(windows))]
        {
            Self {
                value: format!("{}/", self.value),
            }
        }
    }

    fn is_descendant_of(&self, ancestor: &Self) -> bool {
        #[cfg(windows)]
        {
            self.units.len() > ancestor.units.len() + 1
                && self.units[ancestor.units.len()] == b'/' as u16
                && compare_windows_units(&self.units[..ancestor.units.len()], &ancestor.units)
                    == std::cmp::Ordering::Equal
        }
        #[cfg(not(windows))]
        {
            self.value
                .strip_prefix(&ancestor.value)
                .is_some_and(|remainder| remainder.starts_with('/') && remainder.len() > 1)
        }
    }
}

impl PartialEq for PathKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for PathKey {}
impl PartialOrd for PathKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for PathKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        #[cfg(windows)]
        {
            compare_windows_units(&self.units, &other.units)
        }
        #[cfg(not(windows))]
        {
            self.value.cmp(&other.value)
        }
    }
}

fn path_key(path: &str) -> PathKey {
    PathKey::new(path)
}

fn normalized_relative_path(path: &Path) -> Result<String, String> {
    use std::path::Component;
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err("Package path must be relative".into());
    }
    let mut segments = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(segment) => {
                let segment = segment.to_str().ok_or("Package path is not valid UTF-8")?;
                segments.push(segment);
            }
            _ => return Err("Package path is not normalized".into()),
        }
    }
    let normalized = segments.join("/");
    validate_manifest_path(&normalized)?;
    Ok(normalized)
}

fn validate_manifest_identity(id: &str, owner: &str, expected_id: &str) -> Result<(), String> {
    if owner != OWNER || id != expected_id || !safe_name(id) {
        return Err("Package ownership marker does not match this application".into());
    }
    Ok(())
}

fn read_manifest(root: &Path, id: &str) -> Result<PackageManifest, String> {
    let marker = root.join(MARKER);
    let metadata = fs::symlink_metadata(&marker)
        .map_err(|e| format!("Could not inspect package ownership marker: {e}"))?;
    if !metadata.is_file() || is_symlink_or_reparse_point(&metadata) {
        return Err("Package ownership marker must be a regular file, not a link".into());
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err("Package ownership marker exceeds the size limit".into());
    }
    let file = open_file_no_follow(&marker)?;
    let opened_metadata = file
        .metadata()
        .map_err(|e| format!("Could not inspect opened package ownership marker: {e}"))?;
    if !opened_metadata.is_file()
        || is_symlink_or_reparse_point(&opened_metadata)
        || opened_metadata.len() > MAX_MANIFEST_BYTES
    {
        return Err("Package ownership marker changed or is unsafe".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read package ownership marker: {e}"))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("Package ownership marker exceeds the size limit".into());
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Package ownership marker is not valid JSON: {e}"))?;
    if !value.is_object() {
        return Err("Package ownership marker must be a JSON object".into());
    }
    if value.get("manifest_version").is_some() {
        let stored: StoredManifestV2 = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Malformed package manifest v2: {e}"))?;
        validate_manifest_identity(&stored.id, &stored.owner, id)?;
        if stored.manifest_version != 2 {
            return Err("Unsupported package manifest version".into());
        }
        if stored.version.is_empty() {
            return Err("Package manifest v2 has no version".into());
        }
        Ok(PackageManifest::Managed(ManagedManifest::from_paths(
            stored.files,
            stored.dirs,
        )?))
    } else {
        let stored: StoredLegacyManifest = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Malformed legacy package ownership marker: {e}"))?;
        validate_manifest_identity(&stored.id, &stored.owner, id)?;
        Ok(PackageManifest::Legacy)
    }
}

fn safe_directory(path: &Path) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|e| format!("Could not inspect directory {}: {e}", path.display()))?;
    if !metadata.is_dir() || is_symlink_or_reparse_point(&metadata) {
        return Err(format!("Unsafe directory link or type: {}", path.display()));
    }
    fs::canonicalize(path).map_err(|e| e.to_string())
}

fn validate_owned_directory(
    path: &Path,
    base: &Path,
    id: &str,
) -> Result<(PathBuf, PackageManifest), String> {
    let canonical = safe_directory(path)?;
    let canonical_base = safe_directory(base)?;
    if canonical.parent() != Some(canonical_base.as_path()) {
        return Err("Package directory is not a direct child of its install base".into());
    }
    let manifest = read_manifest(path, id)?;
    Ok((canonical, manifest))
}

fn path_present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Could not inspect {}: {error}", path.display())),
    }
}

#[cfg(test)]
fn owned(root: &Path, id: &str) -> bool {
    safe_directory(root).is_ok() && read_manifest(root, id).is_ok()
}

#[derive(Debug)]
struct ScannedEntry {
    path: String,
    directory: bool,
}

fn scan_tree(root: &Path) -> Result<Vec<ScannedEntry>, String> {
    let canonical_root = safe_directory(root)?;
    let mut pending = vec![String::new()];
    let mut entries = Vec::new();
    while let Some(relative_dir) = pending.pop() {
        let directory = canonical_root.join(&relative_dir);
        let children = fs::read_dir(&directory)
            .map_err(|e| format!("Could not scan package directory {directory:?}: {e}"))?;
        for child in children {
            let child = child.map_err(|e| e.to_string())?;
            let name = child
                .file_name()
                .into_string()
                .map_err(|_| "Package contains a non-UTF-8 file name".to_owned())?;
            let relative = if relative_dir.is_empty() {
                name
            } else {
                format!("{relative_dir}/{name}")
            };
            validate_manifest_path(&relative)?;
            let metadata = fs::symlink_metadata(child.path()).map_err(|e| e.to_string())?;
            if is_symlink_or_reparse_point(&metadata) {
                return Err(format!(
                    "Package contains a symlink or reparse point: {relative}"
                ));
            }
            if metadata.is_dir() {
                entries.push(ScannedEntry {
                    path: relative.clone(),
                    directory: true,
                });
                pending.push(relative);
            } else if metadata.is_file() {
                entries.push(ScannedEntry {
                    path: relative,
                    directory: false,
                });
            } else {
                return Err(format!(
                    "Package contains an unsupported file type: {relative}"
                ));
            }
            if entries.len() > MAX_MANIFEST_PATHS {
                return Err("Package tree exceeds the path count limit".into());
            }
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

fn write_package_manifest(
    stage: &Path,
    app: &CatalogApp,
    release: &Release,
) -> Result<ManagedManifest, String> {
    let marker = stage.join(MARKER);
    match fs::symlink_metadata(&marker) {
        Ok(metadata) => {
            if is_symlink_or_reparse_point(&metadata) || !metadata.is_file() {
                return Err("Archive-supplied ownership marker must be a regular file".into());
            }
            fs::remove_file(&marker).map_err(|e| e.to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let entries = scan_tree(stage)?;
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    for entry in entries {
        if entry.directory {
            dirs.insert(entry.path);
        } else {
            files.insert(entry.path);
        }
    }
    files.insert(MARKER.to_owned());
    let manifest =
        ManagedManifest::from_paths(files.into_iter().collect(), dirs.into_iter().collect())?;
    let bytes =
        serde_json::to_vec(&manifest.value(&app.id, &release.tag)).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("Generated package manifest exceeds the size limit".into());
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .map_err(|e| e.to_string())?;
    output.write_all(&bytes).map_err(|e| e.to_string())?;
    output.sync_all().map_err(|e| e.to_string())?;
    Ok(manifest)
}

fn unique_sibling(base: &Path, prefix: &str) -> Result<PathBuf, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    for attempt in 0..1000 {
        let suffix = if attempt == 0 {
            nanos.to_string()
        } else {
            format!("{nanos}-{attempt}")
        };
        let candidate = base.join(format!("{prefix}{suffix}"));
        if !path_present(&candidate)? {
            return Ok(candidate);
        }
    }
    Err("Could not allocate a unique preserved-data directory".into())
}

/// Repairs interrupted portable swaps without recursively deleting either tree.
/// Ownership, direct-child containment, and no-link scans are checked before any rename.
fn recover_portable(base: &Path, app: &CatalogApp) -> Result<Option<PathBuf>, String> {
    safe_directory(base)?;
    let root = base.join(&app.id);
    let backup = base.join(format!(".{}-previous", app.id));
    if !path_present(&backup)? {
        return Ok(None);
    }
    validate_owned_directory(&backup, base, &app.id)?;
    scan_tree(&backup)?;
    if path_present(&root)? {
        if root
            .file_name()
            .is_none_or(|name| name != std::ffi::OsStr::new(&app.id))
        {
            return Err("Package root has an unexpected name".into());
        }
        validate_owned_directory(&root, base, &app.id)?;
        scan_tree(&root)?;
        let quarantine = unique_sibling(base, &format!(".{}-quarantine-", app.id))?;
        rename_package(&backup, &quarantine)
            .map_err(|e| format!("Could not quarantine interrupted package backup: {e}"))?;
        Ok(Some(quarantine))
    } else {
        rename_package(&backup, &root).map_err(|e| {
            format!("Could not restore previous package after interrupted update: {e}")
        })?;
        Ok(None)
    }
}

fn validate_target(
    root: &Path,
    canonical_root: &Path,
    relative: &str,
) -> Result<Option<fs::Metadata>, String> {
    validate_manifest_path(relative)?;
    let mut current = root.to_owned();
    let mut segments = relative.split('/').peekable();
    let mut final_metadata = None;
    while let Some(segment) = segments.next() {
        current.push(segment);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("Could not validate {}: {error}", current.display())),
        };
        if is_symlink_or_reparse_point(&metadata) {
            return Err(format!(
                "Refusing to follow a link at {}",
                current.display()
            ));
        }
        if segments.peek().is_some() {
            if !metadata.is_dir() {
                return Err(format!(
                    "Package path has a non-directory ancestor: {relative}"
                ));
            }
        } else {
            final_metadata = Some(metadata);
        }
    }
    let canonical = fs::canonicalize(&current).map_err(|e| e.to_string())?;
    if canonical == *canonical_root || !canonical.starts_with(canonical_root) {
        return Err("Package target escapes its root".into());
    }
    Ok(final_metadata)
}

fn ensure_safe_directory(
    root: &Path,
    canonical_root: &Path,
    relative: &str,
) -> Result<PathBuf, String> {
    if relative.is_empty() {
        return Ok(root.to_owned());
    }
    validate_manifest_path(relative)?;
    let mut current = root.to_owned();
    for segment in relative.split('/') {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if !metadata.is_dir() || is_symlink_or_reparse_point(&metadata) {
                    return Err(format!("Unsafe merge directory: {}", current.display()));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|e| e.to_string())?;
                let metadata = fs::symlink_metadata(&current).map_err(|e| e.to_string())?;
                if !metadata.is_dir() || is_symlink_or_reparse_point(&metadata) {
                    return Err(format!("Unsafe merge directory: {}", current.display()));
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let canonical = fs::canonicalize(&current).map_err(|e| e.to_string())?;
    if !canonical.starts_with(canonical_root) {
        return Err("Merge directory escapes the staging root".into());
    }
    Ok(current)
}

fn validate_update_collisions(
    old_entries: &[ScannedEntry],
    old_manifest: &ManagedManifest,
    new_manifest: &ManagedManifest,
) -> Result<(), String> {
    for entry in old_entries {
        let managed = if entry.directory {
            old_manifest.manages_dir(&entry.path)
        } else {
            old_manifest.manages_file(&entry.path)
        };
        if managed {
            continue;
        }
        let collision = new_manifest.manages_file(&entry.path)
            || (new_manifest.manages_dir(&entry.path) && !entry.directory)
            || (!entry.directory && new_manifest.has_descendant(&entry.path))
            || new_manifest.has_file_ancestor(&entry.path);
        if collision {
            return Err(format!(
                "Refusing to overwrite unmanaged package path during update: {}",
                entry.path
            ));
        }
    }
    Ok(())
}

fn copy_unknown_file(
    old_root: &Path,
    canonical_old_root: &Path,
    stage: &Path,
    canonical_stage: &Path,
    relative: &str,
) -> Result<(), String> {
    validate_manifest_path(relative)?;
    let source = old_root.join(relative);
    let metadata = fs::symlink_metadata(&source).map_err(|e| e.to_string())?;
    if !metadata.is_file() || is_symlink_or_reparse_point(&metadata) {
        return Err(format!("Refusing to copy unsafe user file: {relative}"));
    }
    let canonical_source = fs::canonicalize(&source).map_err(|e| e.to_string())?;
    if !canonical_source.starts_with(canonical_old_root) {
        return Err("User file escapes the previous package root".into());
    }
    let parent = Path::new(relative)
        .parent()
        .ok_or("Invalid user file path")?;
    let parent_relative = if parent.as_os_str().is_empty() {
        String::new()
    } else {
        normalized_relative_path(parent)?
    };
    let parent_path = ensure_safe_directory(stage, canonical_stage, &parent_relative)?;
    let target = parent_path.join(
        Path::new(relative)
            .file_name()
            .ok_or("Invalid user file name")?,
    );
    let mut input = open_file_no_follow(&source)?;
    let opened_metadata = input.metadata().map_err(|e| e.to_string())?;
    if !opened_metadata.is_file() || is_symlink_or_reparse_point(&opened_metadata) {
        return Err(format!("Refusing to copy unsafe user file: {relative}"));
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|e| format!("Refusing to overwrite merge target {relative}: {e}"))?;
    std::io::copy(&mut input, &mut output).map_err(|e| e.to_string())?;
    output.sync_all().map_err(|e| e.to_string())?;
    Ok(())
}

fn merge_user_entries(
    old_root: &Path,
    canonical_old_root: &Path,
    stage: &Path,
    canonical_stage: &Path,
    entries: &[ScannedEntry],
    old_manifest: &ManagedManifest,
) -> Result<(), String> {
    for entry in entries {
        let managed = if entry.directory {
            old_manifest.manages_dir(&entry.path)
        } else {
            old_manifest.manages_file(&entry.path)
        };
        if managed {
            continue;
        }
        if entry.directory {
            ensure_safe_directory(stage, canonical_stage, &entry.path)?;
        } else {
            copy_unknown_file(
                old_root,
                canonical_old_root,
                stage,
                canonical_stage,
                &entry.path,
            )?;
        }
    }
    Ok(())
}

fn portable(
    path: &Path,
    a: &CatalogApp,
    release: &Release,
    settings: &Settings,
) -> Result<(Installed, Vec<PathBuf>), String> {
    let base = if settings.install_dir.as_os_str().is_empty() {
        model::data_dir().join("apps")
    } else if settings
        .install_dir
        .file_name()
        .is_some_and(|n| n.to_str() == Some(a.id.as_str()))
    {
        settings
            .install_dir
            .parent()
            .ok_or("Invalid install root")?
            .to_owned()
    } else {
        settings.install_dir.clone()
    };
    if !path_present(&base)? {
        fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    }
    safe_directory(&base)?;
    let recovery_quarantine = recover_portable(&base, a)?;
    let result = (|| {
        let stage = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&base)
            .map_err(|e| e.to_string())?;
        extract_zip(path, stage.path())?;
        let mut exe = find_exe(stage.path(), a);
        if exe.is_none() {
            for entry in fs::read_dir(stage.path())
                .map_err(|e| e.to_string())?
                .flatten()
            {
                if fs::symlink_metadata(entry.path()).is_ok_and(|metadata| {
                    metadata.is_dir() && !is_symlink_or_reparse_point(&metadata)
                }) {
                    exe = find_exe(&entry.path(), a);
                    if exe.is_some() {
                        break;
                    }
                }
            }
        }
        let exe = exe.ok_or("Archive contains no recognized executable")?;
        let relative_exe =
            normalized_relative_path(exe.strip_prefix(stage.path()).map_err(|e| e.to_string())?)?;
        let new_manifest = write_package_manifest(stage.path(), a, release)?;
        let root = base.join(&a.id);
        let backup = base.join(format!(".{}-previous", a.id));
        let root_present = path_present(&root)?;
        if root_present {
            if root
                .file_name()
                .is_none_or(|name| name != std::ffi::OsStr::new(&a.id))
            {
                return Err("Package root has an unexpected name".into());
            }
            let (canonical_root, old_manifest) = validate_owned_directory(&root, &base, &a.id)?;
            let old_entries = scan_tree(&root)?;
            if let PackageManifest::Managed(old_manifest) = old_manifest {
                validate_update_collisions(&old_entries, &old_manifest, &new_manifest)?;
                let canonical_stage = safe_directory(stage.path())?;
                merge_user_entries(
                    &root,
                    &canonical_root,
                    stage.path(),
                    &canonical_stage,
                    &old_entries,
                    &old_manifest,
                )?;
            }
        }
        if path_present(&backup)? {
            return Err("Previous installation backup requires recovery".into());
        }
        let backup_created = root_present;
        if backup_created {
            rename_package(&root, &backup)
                .map_err(|e| format!("Could not preserve previous package root: {e}"))?;
        }
        if let Err(error) = rename_package(stage.path(), &root) {
            if backup_created && let Err(rollback) = rename_package(&backup, &root) {
                return Err(format!(
                    "Could not promote package: {error}; rollback also failed, previous root remains at {}: {rollback}",
                    backup.display()
                ));
            }
            return Err(format!("Could not promote package: {error}"));
        }
        let mut preserved = Vec::new();
        if let Some(quarantine) = &recovery_quarantine {
            preserved.push(quarantine.clone());
        }
        if backup_created {
            preserved.push(backup);
        }
        Ok((
            Installed {
                version: release.tag.clone(),
                exe: root.join(relative_exe),
                root,
                kind: "portable".into(),
                product_code: None,
                managed: true,
            },
            preserved,
        ))
    })();
    result.map_err(|error| match &recovery_quarantine {
        Some(quarantine) => format!(
            "{error}; recovered package data preserved at {}",
            quarantine.display()
        ),
        None => error,
    })
}

#[derive(Debug)]
struct PortableRemoval {
    preserved: PathBuf,
    warning: Option<String>,
}

fn safe_executable(installed: &Installed, canonical_root: &Path) -> Result<(), String> {
    if !installed
        .exe
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return Err("Portable executable path is not an executable file".into());
    }
    let metadata = fs::symlink_metadata(&installed.exe)
        .map_err(|e| format!("Could not inspect portable executable: {e}"))?;
    if !metadata.is_file() || is_symlink_or_reparse_point(&metadata) {
        return Err("Portable executable must be a regular file, not a link".into());
    }
    let canonical = fs::canonicalize(&installed.exe).map_err(|e| e.to_string())?;
    if !canonical.starts_with(canonical_root) {
        return Err("Executable is outside package root".into());
    }
    Ok(())
}

fn cleanup_quarantine(quarantine: &Path, manifest: &ManagedManifest) -> Vec<String> {
    let mut warnings = Vec::new();
    let canonical_root = match safe_directory(quarantine) {
        Ok(root) => root,
        Err(error) => {
            return vec![format!(
                "Could not validate preserved data directory: {error}"
            )];
        }
    };
    for file in &manifest.files {
        match validate_target(quarantine, &canonical_root, file) {
            Ok(None) => {}
            Ok(Some(metadata)) if metadata.is_file() => {
                #[cfg(windows)]
                if metadata.permissions().readonly() {
                    warnings.push(format!(
                        "Managed file {file} is read-only and was preserved"
                    ));
                    continue;
                }
                if let Err(error) = fs::remove_file(quarantine.join(file))
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    warnings.push(format!("Could not remove managed file {file}: {error}"));
                }
            }
            Ok(Some(_)) => warnings.push(format!(
                "Managed file {file} was replaced by another type and was preserved"
            )),
            Err(error) => warnings.push(format!(
                "Could not safely validate managed file {file}: {error}"
            )),
        }
    }
    let mut dirs: Vec<_> = manifest.dirs.iter().collect();
    dirs.sort_by(|left, right| {
        right
            .matches('/')
            .count()
            .cmp(&left.matches('/').count())
            .then_with(|| left.cmp(right))
    });
    for dir in dirs {
        match validate_target(quarantine, &canonical_root, dir) {
            Ok(None) => {}
            Ok(Some(metadata)) if metadata.is_dir() => {
                if let Err(error) = fs::remove_dir(quarantine.join(dir))
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    warnings.push(format!("Could not remove managed directory {dir}: {error}"));
                }
            }
            Ok(Some(_)) => warnings.push(format!(
                "Managed directory {dir} was replaced by another type and was preserved"
            )),
            Err(error) => warnings.push(format!(
                "Could not safely validate managed directory {dir}: {error}"
            )),
        }
    }
    warnings
}

fn finish_quarantine(quarantine: &Path, manifest: &ManagedManifest) -> PortableRemoval {
    let warnings = cleanup_quarantine(quarantine, manifest);
    let warning = (!warnings.is_empty())
        .then(|| format!("Managed cleanup was partial: {}", warnings.join("; ")));
    PortableRemoval {
        preserved: quarantine.to_owned(),
        warning,
    }
}

fn uninstall_portable(installed: &Installed, id: &str) -> Result<PortableRemoval, String> {
    if !installed.managed || !matches!(installed.kind.as_str(), "portable" | "zip") {
        return Err("Refusing to remove an unowned portable directory".into());
    }
    if installed
        .root
        .file_name()
        .is_none_or(|name| name != std::ffi::OsStr::new(id))
    {
        return Err("Portable package root does not match the application id".into());
    }
    let base = installed.root.parent().ok_or("Invalid package root")?;
    let (canonical_root, manifest) = validate_owned_directory(&installed.root, base, id)?;
    let PackageManifest::Managed(manifest) = manifest else {
        return Err(
            "Legacy or unclassifiable portable installs cannot be safely uninstalled".into(),
        );
    };
    safe_executable(installed, &canonical_root)?;
    scan_tree(&installed.root)?;
    for file in &manifest.files {
        validate_target(&installed.root, &canonical_root, file)?;
    }
    for dir in &manifest.dirs {
        validate_target(&installed.root, &canonical_root, dir)?;
    }
    let quarantine = unique_sibling(base, &format!(".{id}-uninstalled-"))?;
    rename_package(&installed.root, &quarantine)
        .map_err(|e| format!("Could not quarantine portable installation: {e}"))?;
    Ok(finish_quarantine(&quarantine, &manifest))
}
fn msiexec() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"))
        .join("System32")
        .join("msiexec.exe")
}
fn msi_status(status: std::process::ExitStatus) -> Result<(), String> {
    match status.code() {
        Some(0 | 1641 | 3010) => Ok(()),
        Some(n) => Err(format!("Windows Installer returned {n}")),
        None => Err("Windows Installer terminated unexpectedly".into()),
    }
}
#[derive(Debug, Eq, PartialEq)]
enum MsiRemovalExit {
    Complete,
    RestartRequired,
}

fn msi_removal_exit(code: Option<i32>) -> Result<MsiRemovalExit, String> {
    match code {
        Some(0) => Ok(MsiRemovalExit::Complete),
        Some(1641 | 3010) => Ok(MsiRemovalExit::RestartRequired),
        Some(n) => Err(format!("Windows Installer returned {n}")),
        None => Err("Windows Installer terminated unexpectedly".into()),
    }
}
#[derive(Debug)]
enum RemovalOutcome {
    Removed(Vec<PathBuf>, Option<String>),
    RestartRequired,
}

fn removal_event(id: String, result: Result<RemovalOutcome, String>) -> Event {
    match result {
        Ok(RemovalOutcome::Removed(preserved, warning)) => Event::Removed {
            id,
            preserved,
            warning,
        },
        Ok(RemovalOutcome::RestartRequired) => Event::MsiRemovalPending { id },
        Err(message) => Event::Error {
            id,
            message,
            recovery: Vec::new(),
        },
    }
}
#[derive(Debug)]
struct InstallError {
    message: String,
    recovery: Vec<RecoveryNotice>,
}

impl From<String> for InstallError {
    fn from(message: String) -> Self {
        Self {
            message,
            recovery: Vec::new(),
        }
    }
}

impl From<&str> for InstallError {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}

fn msi_install_outcome(
    id: &str,
    discovery: DiscoveryResult,
) -> Result<(Installed, Vec<PathBuf>, Vec<RecoveryNotice>), InstallError> {
    let Some(installed) = discovery.installed.get(id).cloned() else {
        return Err(InstallError {
            message: "Installer completed but no executable was detected; refresh after restart"
                .to_string(),
            recovery: discovery.recovery,
        });
    };
    Ok((installed, Vec::new(), discovery.recovery))
}

pub fn spawn_install(
    id: &str,
    release: Release,
    settings: Settings,
    control: Arc<TransferControl>,
    capabilities: Capabilities,
    tx: Sender<Event>,
) -> Result<(), String> {
    capabilities.require_package_mutation()?;
    capabilities.require_persistence()?;
    capabilities.require_network()?;
    let id = id.to_owned();
    spawn(move || {
        let _mutation = PACKAGE_MUTATION.lock().unwrap_or_else(|e| e.into_inner());
        let result: Result<_, InstallError> = (|| -> Result<_, InstallError> {
            let a = model::app(&id).ok_or("Unknown application")?;
            let asset = select_asset(&release, &settings.package_format)
                .ok_or("No Windows x64 package in this release")?;
            if !safe_url(&asset.url, &a.repo) {
                return Err("Package URL is outside the application repository".into());
            }
            let c = client()?;
            let checksum = resolve_package_checksum(&c, &release, asset, &a.repo)?;
            let dir = model::data_dir().join("downloads").join(&id);
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let key = package_cache_key(asset, &checksum);
            let path = dir.join(format!("{}-{}", &key[..16], asset.name));
            transfer(
                &c,
                &asset.url,
                &path,
                asset.size,
                &control,
                |downloaded, total| {
                    let _ = tx.send(Event::Progress {
                        id: id.clone(),
                        downloaded,
                        total,
                        phase: "Downloading".into(),
                    });
                },
            )?;
            if let Err(error) = verify_hash(&path, &checksum) {
                let _ = fs::remove_file(&path);
                return Err(error.into());
            }
            if control.cancelled.load(Ordering::Relaxed) {
                return Err("Installation cancelled".into());
            }
            let _ = tx.send(Event::Progress {
                id: id.clone(),
                downloaded: asset.size,
                total: asset.size,
                phase: "Installing".into(),
            });
            if settings.package_format != "msi" {
                let (installed, preserved) = portable(&path, &a, &release, &settings)?;
                return Ok((installed, preserved, Vec::new()));
            }
            let mut command = std::process::Command::new(msiexec());
            command
                .arg("/i")
                .arg(&path)
                .args(["/passive", "/norestart"]);
            if !settings.install_dir.as_os_str().is_empty() {
                command.arg(format!("INSTALLFOLDER={}", settings.install_dir.display()));
            }
            let status = command.status().map_err(|e| e.to_string())?;
            let reboot = matches!(status.code(), Some(1641 | 3010));
            msi_status(status)?;
            if reboot {
                let _ = tx.send(Event::Progress {
                    id: id.clone(),
                    downloaded: asset.size,
                    total: asset.size,
                    phase: "Installed; Windows restart required".into(),
                });
            }
            msi_install_outcome(
                &id,
                discover_catalog_locked(&State::default(), &model::catalog(), true),
            )
        })();
        let event = match result {
            Ok((installed, preserved, recovery)) => Event::Installed {
                id,
                installed,
                preserved,
                recovery,
            },
            Err(InstallError { message, recovery }) => Event::Error {
                id,
                message,
                recovery,
            },
        };
        let _ = tx.send(event);
    });
    Ok(())
}
fn run_msi_removal(product_code: &str) -> Result<Option<i32>, String> {
    let code = std::process::Command::new(msiexec())
        .args(["/x", product_code, "/passive", "/norestart"])
        .status()
        .map_err(|e| e.to_string())?
        .code();
    Ok(code)
}

fn spawn_remove_inner(
    id: &str,
    installed: Installed,
    capabilities: Capabilities,
    tx: Sender<Event>,
    known_app: impl Fn(&str) -> bool + Send + 'static,
    run_msi: impl Fn(&str) -> Result<Option<i32>, String> + Send + 'static,
) -> Result<(), String> {
    capabilities.require_package_mutation()?;
    let id = id.to_owned();
    spawn(move || {
        let _mutation = PACKAGE_MUTATION.lock().unwrap_or_else(|e| e.into_inner());
        let result = (|| {
            if !known_app(&id) {
                return Err("Unknown application".into());
            }
            if installed.kind == "msi" {
                let code = installed
                    .product_code
                    .as_deref()
                    .filter(|s| guid(s))
                    .ok_or("No validated MSI product code")?;
                let exit = msi_removal_exit(run_msi(code)?)?;
                if exit == MsiRemovalExit::RestartRequired {
                    Ok(RemovalOutcome::RestartRequired)
                } else {
                    Ok(RemovalOutcome::Removed(Vec::new(), None))
                }
            } else {
                let removal = uninstall_portable(&installed, &id)?;
                Ok(RemovalOutcome::Removed(
                    vec![removal.preserved],
                    removal.warning,
                ))
            }
        })();
        let _ = tx.send(removal_event(id, result));
    });
    Ok(())
}

pub fn spawn_remove(
    id: &str,
    installed: Installed,
    capabilities: Capabilities,
    tx: Sender<Event>,
) -> Result<(), String> {
    spawn_remove_inner(
        id,
        installed,
        capabilities,
        tx,
        |id| model::app(id).is_some(),
        run_msi_removal,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom};

    #[test]
    fn diagnostic_backend_entry_points_fail_before_starting_workers() {
        let policy = crate::Capabilities::diagnostic();
        let (tx, rx) = std::sync::mpsc::channel();
        let installed = Installed {
            version: String::new(),
            exe: PathBuf::from("missing.exe"),
            root: PathBuf::from("missing"),
            kind: "portable".into(),
            product_code: None,
            managed: true,
        };

        assert!(spawn_history("missing-app", policy, tx.clone()).is_err());
        assert!(spawn_check(Settings::default(), policy, tx.clone(), 0).is_err());
        assert!(spawn_discover(State::default(), policy, tx.clone()).is_err());
        assert!(
            spawn_install(
                "missing-app",
                release(&[]),
                Settings::default(),
                Arc::new(TransferControl::default()),
                policy,
                tx.clone(),
            )
            .is_err()
        );
        assert!(spawn_remove("missing-app", installed.clone(), policy, tx.clone()).is_err());
        assert_eq!(
            launch(&installed, policy).unwrap_err(),
            "Package and external-process actions are disabled."
        );
        assert!(rx.try_recv().is_err(), "denied work must not emit events");
    }

    #[test]
    fn m1_msi_removal_exit_distinguishes_completion_from_reboot() {
        assert_eq!(msi_removal_exit(Some(0)), Ok(MsiRemovalExit::Complete));
        assert_eq!(
            msi_removal_exit(Some(1641)),
            Ok(MsiRemovalExit::RestartRequired)
        );
        assert_eq!(
            msi_removal_exit(Some(3010)),
            Ok(MsiRemovalExit::RestartRequired)
        );
        assert!(msi_removal_exit(Some(1603)).unwrap_err().contains("1603"));
        assert!(msi_removal_exit(None).unwrap_err().contains("terminated"));
    }

    #[test]
    fn m1_removal_event_reports_pending_reboot_separately() {
        let pending = removal_event("test-app".into(), Ok(RemovalOutcome::RestartRequired));
        assert!(matches!(
            pending,
            Event::MsiRemovalPending { id } if id == "test-app"
        ));

        let preserved = vec![PathBuf::from("fixtures/.test-app-uninstalled-1")];
        let removed = removal_event(
            "test-app".into(),
            Ok(RemovalOutcome::Removed(
                preserved.clone(),
                Some("managed file retained".into()),
            )),
        );
        assert!(matches!(
            removed,
            Event::Removed {
                id,
                preserved: actual,
                warning,
            } if id == "test-app" && actual == preserved && warning.as_deref() == Some("managed file retained")
        ));

        let failed = removal_event("test-app".into(), Err("removal failed".into()));
        assert!(matches!(
            failed,
            Event::Error {
                id,
                message,
                recovery,
            } if id == "test-app" && message == "removal failed" && recovery.is_empty()
        ));
    }

    #[test]
    fn m1_pending_msi_confirmation_requires_authoritative_absence() {
        let mut state = State::default();
        state.pending_msi_removals.insert("test-app".into());
        state.installed.insert(
            "test-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: PathBuf::from("missing/TestApp.exe"),
                root: PathBuf::from("missing"),
                kind: "msi".into(),
                product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
                managed: false,
            },
        );

        let (complete, confirmed) =
            confirm_pending_msi_removals(&state, |_| MsiRegistration::Present);
        assert!(complete);
        assert!(confirmed.is_empty());

        let (complete, confirmed) =
            confirm_pending_msi_removals(&state, |_| MsiRegistration::Absent);
        assert!(complete);
        assert_eq!(confirmed, BTreeSet::from(["test-app".into()]));

        let (complete, confirmed) =
            confirm_pending_msi_removals(&state, |_| MsiRegistration::Unknown);
        assert!(!complete);
        assert!(confirmed.is_empty());

        state.installed.get_mut("test-app").unwrap().product_code = None;
        let (complete, confirmed) =
            confirm_pending_msi_removals(&state, |_| MsiRegistration::Absent);
        assert!(!complete);
        assert!(confirmed.is_empty());
    }

    #[test]
    fn h5_spawn_check_stamps_request_generation() {
        let (tx, rx) = std::sync::mpsc::channel();

        spawn_check(Settings::default(), Capabilities::ordinary(false), tx, 42).unwrap();

        let Event::CheckFinished { generation, errors } =
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected check completion");
        };
        assert_eq!(generation, 42);
        assert!(errors.is_empty());
    }

    #[test]
    fn h5_spawn_check_stamps_each_release_generation() {
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_check_inner(
            Settings::default(),
            Capabilities::ordinary(false),
            tx,
            77,
            vec![app_fixture()],
            |_, _, _| Ok(release_tag("v9.0.0")),
        )
        .unwrap();

        let Event::Release {
            generation,
            id,
            release,
            error,
        } = rx.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected release event");
        };
        assert_eq!(generation, 77);
        assert_eq!(id, "test-app");
        assert_eq!(release.unwrap().tag, "v9.0.0");
        assert!(error.is_none());

        let Event::CheckFinished { generation, errors } =
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected check completion");
        };
        assert_eq!(generation, 77);
        assert!(errors.is_empty());
    }

    #[test]
    fn m1_registry_root_missing_is_a_checked_empty_view() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);

        assert!(matches!(
            registry_root::<()>(Err(missing)),
            RegistryRoot::Missing
        ));
        assert!(matches!(
            registry_root::<()>(Err(denied)),
            RegistryRoot::Incomplete
        ));
        assert!(matches!(registry_root(Ok(())), RegistryRoot::Opened(())));
    }

    #[test]
    fn m1_missing_registration_root_does_not_block_authoritative_absence() {
        use MsiRegistrationView::*;
        let mut state = State::default();
        state.pending_msi_removals.insert("test-app".into());
        state.installed.insert(
            "test-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: PathBuf::from("missing/TestApp.exe"),
                root: PathBuf::from("missing"),
                kind: "msi".into(),
                product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
                managed: false,
            },
        );

        assert_eq!(
            msi_registration_from_views([MissingRoot, Absent, MissingRoot, Absent]),
            MsiRegistration::Absent
        );
        assert_eq!(
            msi_registration_from_views([MissingRoot, Present, MissingRoot, Absent]),
            MsiRegistration::Present
        );
        assert_eq!(
            msi_registration_from_views([Incomplete, Absent, MissingRoot, Absent]),
            MsiRegistration::Unknown
        );
        assert_eq!(
            msi_registration_from_views([MissingRoot; 4]),
            MsiRegistration::Absent
        );

        let (complete, confirmed) = confirm_pending_msi_removals(&state, |_| {
            msi_registration_from_views([MissingRoot, Absent, MissingRoot, Absent])
        });
        assert!(complete);
        assert_eq!(confirmed, BTreeSet::from(["test-app".into()]));
    }

    #[test]
    fn m1_spawn_remove_emits_pending_event_for_reboot_exit() {
        let (tx, rx) = std::sync::mpsc::channel();
        let installed = Installed {
            version: "1.0.0".into(),
            exe: PathBuf::from("fixtures/TestApp.exe"),
            root: PathBuf::from("fixtures"),
            kind: "msi".into(),
            product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
            managed: false,
        };

        for code in [1641, 3010] {
            spawn_remove_inner(
                "test-app",
                installed.clone(),
                Capabilities::ordinary(false),
                tx.clone(),
                |_| true,
                move |_| Ok(Some(code)),
            )
            .unwrap();
            let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(matches!(
                event,
                Event::MsiRemovalPending { id } if id == "test-app"
            ));
        }
    }

    #[test]
    fn m1_spawn_remove_emits_removed_only_for_success_exit() {
        let (tx, rx) = std::sync::mpsc::channel();
        let installed = Installed {
            version: "1.0.0".into(),
            exe: PathBuf::from("fixtures/TestApp.exe"),
            root: PathBuf::from("fixtures"),
            kind: "msi".into(),
            product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
            managed: false,
        };
        spawn_remove_inner(
            "test-app",
            installed,
            Capabilities::ordinary(false),
            tx,
            |_| true,
            move |_| Ok(Some(0)),
        )
        .unwrap();
        let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(event, Event::Removed { id, .. } if id == "test-app"));
    }

    #[test]
    fn m1_discovery_keeps_pending_msi_without_executable_until_registration_absent() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state.pending_msi_removals.insert("test-app".into());
        state.installed.insert(
            "test-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: d.path().join("missing/TestApp.exe"),
                root: d.path().join("missing"),
                kind: "msi".into(),
                product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
                managed: false,
            },
        );
        let app = app_fixture();

        let present =
            discover_catalog_with_registration(&state, std::slice::from_ref(&app), false, |_| {
                MsiRegistration::Present
            });
        assert!(present.complete);
        assert!(present.confirmed_removed.is_empty());
        assert!(present.installed.contains_key("test-app"));

        let unknown =
            discover_catalog_with_registration(&state, std::slice::from_ref(&app), false, |_| {
                MsiRegistration::Unknown
            });
        assert!(!unknown.complete);
        assert!(unknown.confirmed_removed.is_empty());
        assert!(unknown.installed.contains_key("test-app"));

        let absent =
            discover_catalog_with_registration(&state, std::slice::from_ref(&app), false, |_| {
                MsiRegistration::Absent
            });
        assert!(absent.complete);
        assert_eq!(
            absent.confirmed_removed,
            BTreeSet::from(["test-app".into()])
        );
    }

    #[test]
    fn m1_discovery_event_preserves_incomplete_confirmation() {
        let mut state = State::default();
        state.pending_msi_removals.insert("test-app".into());
        state.installed.insert(
            "test-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: PathBuf::from("missing/TestApp.exe"),
                root: PathBuf::from("missing"),
                kind: "msi".into(),
                product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
                managed: false,
            },
        );
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_discover_inner(state, Capabilities::ordinary(false), tx, false, |_| {
            MsiRegistration::Unknown
        })
        .unwrap();
        let Event::Discovered {
            installed,
            complete,
            confirmed_removed,
            ..
        } = rx.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected discovery event");
        };
        assert!(!complete);
        assert!(confirmed_removed.is_empty());
        assert!(installed.contains_key("test-app"));
    }

    #[test]
    fn m1_discovery_event_path_carries_authoritative_absence() {
        use MsiRegistrationView::*;
        let mut state = State::default();
        state.pending_msi_removals.insert("test-app".into());
        state.installed.insert(
            "test-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: PathBuf::from("missing/TestApp.exe"),
                root: PathBuf::from("missing"),
                kind: "msi".into(),
                product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
                managed: false,
            },
        );
        let (tx, rx) = std::sync::mpsc::channel();

        spawn_discover_inner(state, Capabilities::ordinary(false), tx, false, |_| {
            msi_registration_from_views([MissingRoot, Absent, MissingRoot, Absent])
        })
        .unwrap();

        let Event::Discovered {
            installed,
            complete,
            confirmed_removed,
            ..
        } = rx.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected discovery event");
        };
        assert!(complete);
        assert_eq!(confirmed_removed, BTreeSet::from(["test-app".into()]));
        assert!(installed.contains_key("test-app"));
    }

    fn release(names: &[&str]) -> Release {
        Release {
            tag: "v1.0.0".into(),
            notes: String::new(),
            published_at: String::new(),
            url: String::new(),
            prerelease: false,
            assets: names
                .iter()
                .map(|n| Asset {
                    name: n.to_string(),
                    url: String::new(),
                    size: 0,
                    sha256: None,
                })
                .collect(),
        }
    }
    fn app_fixture() -> CatalogApp {
        CatalogApp {
            id: "test-app".into(),
            name: "Test App".into(),
            technical_name: "Test App".into(),
            repo: "owner/test-app".into(),
            tagline: "Test fixture.".into(),
            description: "Test fixture.".into(),
            color: [90, 120, 180],
            community: false,
        }
    }

    #[test]
    fn windows_assets_only() {
        let r = release(&[
            "app-linux-x64.zip",
            "app-windows-arm64.zip",
            "app-windows-i686.msi",
            "app-windows-x64.zip",
            "app-x64.msi",
        ]);
        assert_eq!(
            select_asset(&r, "portable").unwrap().name,
            "app-windows-x64.zip"
        );
        assert_eq!(select_asset(&r, "msi").unwrap().name, "app-x64.msi");
        assert!(
            select_asset(
                &release(&["app-macos-x64.zip", "app-arm64.msi"]),
                "portable"
            )
            .is_none()
        );
    }
    #[test]
    fn install_format_keeps_the_installed_format_and_falls_back_on_first_install() {
        let both = release(&["app-windows-x64.msi", "app-windows-x64.zip"]);
        let msi_only = release(&["app-windows-x64.msi"]);
        let zip_only = release(&["app-windows-x64.zip"]);
        assert_eq!(
            install_format(&both, "portable", Some("msi")).as_deref(),
            Some("msi")
        );
        assert_eq!(
            install_format(&both, "msi", Some("portable")).as_deref(),
            Some("portable")
        );
        assert_eq!(
            install_format(&msi_only, "portable", Some("portable")),
            None
        );
        assert_eq!(
            install_format(&zip_only, "msi", None).as_deref(),
            Some("portable")
        );
        assert_eq!(
            install_format(&msi_only, "portable", None).as_deref(),
            Some("msi")
        );
        assert_eq!(
            install_format(&release(&["app-linux-x64.zip"]), "msi", None),
            None
        );
        assert_eq!(install_format(&both, "msi", None).as_deref(), Some("msi"));
        assert_eq!(
            install_format(&both, "portable", None).as_deref(),
            Some("portable")
        );
    }

    #[test]
    fn urls_confined() {
        assert!(safe_url(
            "https://github.com/owner/test-app/releases/download/v1/app-x64.msi",
            "owner/test-app"
        ));
        for s in [
            "https://github.com/evil/test-app/releases/download/v1/app.msi",
            "https://github.com/owner/test-app/releases/download/v1/../app.msi",
            "https://github.com/owner/test-app/releases/download/v1/%2e%2e",
        ] {
            assert!(!safe_url(s, "owner/test-app"));
        }
    }
    #[test]
    fn hash_mismatch() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let p = d.path().join("p");
        fs::write(&p, b"abc").unwrap();
        assert!(
            verify_hash(
                &p,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
            .is_ok()
        );
        assert!(verify_hash(&p, &"0".repeat(64)).is_err());
    }
    #[test]
    fn m3_backend_client_rejects_plaintext_urls_before_network() {
        let error = client()
            .unwrap()
            .get("http://127.0.0.1:1/unused")
            .send()
            .unwrap_err();
        assert!(error.is_builder(), "{error}");
    }

    #[test]
    fn download_asset_requires_sha256_even_for_a_complete_file() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let destination = d.path().join("app-x64.msi");
        fs::write(&destination, b"abc").unwrap();
        let asset = Asset {
            name: "app-x64.msi".into(),
            url: "https://github.com/owner/test-app/releases/download/v1/app-x64.msi".into(),
            size: 3,
            sha256: None,
        };

        let error = download_asset(&asset, &destination, &TransferControl::default(), |_, _| {})
            .unwrap_err();

        assert!(error.contains("SHA256"), "{error}");
        assert_eq!(fs::read(destination).unwrap(), b"abc");
    }

    #[test]
    fn package_checksum_is_required_and_cache_identity_includes_it() {
        let asset = Asset {
            name: "app-x64.msi".into(),
            url: "https://github.com/owner/test-app/releases/download/v1/app-x64.msi".into(),
            size: 3,
            sha256: None,
        };
        let error = resolve_package_checksum(
            &test_client().unwrap(),
            &release(&[]),
            &asset,
            "owner/test-app",
        )
        .unwrap_err();
        assert!(error.contains("SHA256"), "{error}");

        let digest = "a".repeat(64);
        let mut changed_digest = asset.clone();
        changed_digest.sha256 = Some(digest.clone());
        let mut changed_size = asset.clone();
        changed_size.sha256 = Some(digest.clone());
        changed_size.size += 1;
        assert_eq!(
            package_cache_key(&changed_digest, &digest),
            package_cache_key(&changed_digest, &digest)
        );
        assert_ne!(
            package_cache_key(&changed_digest, &digest),
            package_cache_key(&changed_size, &digest)
        );
        assert_ne!(
            package_cache_key(&changed_digest, &digest),
            package_cache_key(&changed_digest, &"b".repeat(64))
        );
    }

    #[test]
    fn invalid_package_checksum_metadata_does_not_fall_back_to_a_sidecar() {
        let mut asset = Asset {
            name: "app-x64.msi".into(),
            url: "https://github.com/owner/test-app/releases/download/v1/app-x64.msi".into(),
            size: 3,
            sha256: Some("invalid".into()),
        };
        let mut sidecar = asset.clone();
        sidecar.name = "app-x64.msi.sha256".into();
        sidecar.url = "http://127.0.0.1:1/must-not-be-fetched".into();
        let mut release = release(&[]);
        release.assets.push(sidecar);

        let error =
            resolve_package_checksum(&test_client().unwrap(), &release, &asset, "owner/test-app")
                .unwrap_err();

        assert!(error.contains("valid SHA256"), "{error}");
        asset.sha256 = Some("a".repeat(64));
        assert_eq!(
            resolve_package_checksum(&test_client().unwrap(), &release, &asset, "owner/test-app")
                .unwrap(),
            "a".repeat(64)
        );
    }

    #[test]
    fn checksum_sidecar_parser_matches_the_exact_package_name() {
        let digest = "a".repeat(64);
        let text = format!("{}  other.msi\n{} *app-x64.msi\n", "b".repeat(64), digest);
        assert_eq!(
            checksum_from_text(&text, "app-x64.msi", "SHA256SUMS"),
            Some(digest.clone())
        );
        assert_eq!(
            checksum_from_text(&digest, "app-x64.msi", "app-x64.msi.sha256"),
            Some(digest.clone())
        );
        assert_eq!(
            checksum_from_text(
                &format!("{digest}  app-x64.msi.extra"),
                "app-x64.msi",
                "SHA256SUMS"
            ),
            None
        );
    }

    #[test]
    fn unsafe_zip() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        for name in ["../escape.exe", "C:/escape.exe", "folder\\escape.exe"] {
            let path = d.path().join("test.zip");
            let mut z = zip::ZipWriter::new(File::create(&path).unwrap());
            z.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"bad").unwrap();
            z.finish().unwrap();
            assert!(extract_zip(&path, &d.path().join("out")).is_err());
        }
    }
    fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in entries {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn zip_with_understated_sizes(
        entries: &[(&str, &[u8])],
        declared_sizes: &[u64],
        compression_method: zip::CompressionMethod,
    ) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in entries {
            let options =
                zip::write::SimpleFileOptions::default().compression_method(compression_method);
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        let mut bytes = zip.finish().unwrap().into_inner();
        assert_eq!(entries.len(), declared_sizes.len());
        let eocd = bytes.len() - 22;
        assert_eq!(&bytes[eocd..eocd + 4], b"PK\x05\x06");
        let entry_count = u16::from_le_bytes(bytes[eocd + 10..eocd + 12].try_into().unwrap());
        assert_eq!(usize::from(entry_count), entries.len());
        let central_offset = usize::try_from(u32::from_le_bytes(
            bytes[eocd + 16..eocd + 20].try_into().unwrap(),
        ))
        .unwrap();
        let mut central = central_offset;
        for ((_, data), declared_size) in entries.iter().zip(declared_sizes) {
            assert!(u64::try_from(data.len()).unwrap() > *declared_size);
            assert_eq!(&bytes[central..central + 4], b"PK\x01\x02");
            let local_offset = usize::try_from(u32::from_le_bytes(
                bytes[central + 42..central + 46].try_into().unwrap(),
            ))
            .unwrap();
            assert_eq!(&bytes[local_offset..local_offset + 4], b"PK\x03\x04");
            let size_bytes = u32::try_from(*declared_size).unwrap().to_le_bytes();
            // Leave the compressed data and original CRC intact.
            for offset in [central + 24, local_offset + 22] {
                bytes[offset..offset + 4].copy_from_slice(&size_bytes);
            }
            let name_len = usize::from(u16::from_le_bytes(
                bytes[central + 28..central + 30].try_into().unwrap(),
            ));
            let extra_len = usize::from(u16::from_le_bytes(
                bytes[central + 30..central + 32].try_into().unwrap(),
            ));
            let comment_len = usize::from(u16::from_le_bytes(
                bytes[central + 32..central + 34].try_into().unwrap(),
            ));
            central += 46 + name_len + extra_len + comment_len;
        }
        assert_eq!(central, eocd);
        bytes
    }

    fn stored_zip_with_understated_sizes(
        entries: &[(&str, &[u8])],
        declared_sizes: &[u64],
    ) -> Vec<u8> {
        zip_with_understated_sizes(entries, declared_sizes, zip::CompressionMethod::Stored)
    }

    fn deflated_zip_with_understated_sizes(
        entries: &[(&str, &[u8])],
        declared_sizes: &[u64],
    ) -> Vec<u8> {
        zip_with_understated_sizes(entries, declared_sizes, zip::CompressionMethod::Deflated)
    }

    fn standard_eocd_offset(bytes: &[u8]) -> usize {
        let offset = bytes.len() - 22;
        assert_eq!(&bytes[offset..offset + 4], b"PK\x05\x06");
        offset
    }

    fn zip64_archive(bytes: Vec<u8>, entry_count: u64) -> Vec<u8> {
        zip64_archive_with_layout(bytes, entry_count, 0, 0)
    }

    fn zip64_archive_with_layout(
        bytes: Vec<u8>,
        entry_count: u64,
        prefix_len: usize,
        extensible_len: usize,
    ) -> Vec<u8> {
        let eocd = standard_eocd_offset(&bytes);
        let central_size = u64::from(u32::from_le_bytes(
            bytes[eocd + 12..eocd + 16].try_into().unwrap(),
        ));
        let central_offset = u64::from(u32::from_le_bytes(
            bytes[eocd + 16..eocd + 20].try_into().unwrap(),
        ));
        let zip64 = prefix_len + eocd;
        let locator = zip64 + 56 + extensible_len;
        let standard = locator + 20;
        let mut output = Vec::with_capacity(standard + 22);
        output.resize(prefix_len, b'S');
        output.extend_from_slice(&bytes[..eocd]);
        output.resize(standard + 22, 0);

        output[zip64..zip64 + 4].copy_from_slice(b"PK\x06\x06");
        output[zip64 + 4..zip64 + 12]
            .copy_from_slice(&(44u64 + extensible_len as u64).to_le_bytes());
        output[zip64 + 12..zip64 + 14].copy_from_slice(&45u16.to_le_bytes());
        output[zip64 + 14..zip64 + 16].copy_from_slice(&45u16.to_le_bytes());
        output[zip64 + 24..zip64 + 32].copy_from_slice(&entry_count.to_le_bytes());
        output[zip64 + 32..zip64 + 40].copy_from_slice(&entry_count.to_le_bytes());
        output[zip64 + 40..zip64 + 48].copy_from_slice(&central_size.to_le_bytes());
        output[zip64 + 48..zip64 + 56].copy_from_slice(&central_offset.to_le_bytes());

        output[locator..locator + 4].copy_from_slice(b"PK\x06\x07");
        output[locator + 8..locator + 16]
            .copy_from_slice(&u64::try_from(zip64 - prefix_len).unwrap().to_le_bytes());
        output[locator + 16..locator + 20].copy_from_slice(&1u32.to_le_bytes());

        output[standard..standard + 4].copy_from_slice(b"PK\x05\x06");
        output[standard + 8..standard + 10].copy_from_slice(&u16::MAX.to_le_bytes());
        output[standard + 10..standard + 12].copy_from_slice(&u16::MAX.to_le_bytes());
        output[standard + 12..standard + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        output[standard + 16..standard + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        output
    }

    fn preflight_fixture(
        bytes: &[u8],
        max_entries: usize,
        max_metadata_bytes: u64,
    ) -> Result<u64, String> {
        preflight_fixture_result(bytes, max_entries, max_metadata_bytes)
            .map(|result| result.archive_offset)
    }

    fn preflight_fixture_result(
        bytes: &[u8],
        max_entries: usize,
        max_metadata_bytes: u64,
    ) -> Result<ZipPreflight, String> {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(bytes).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        preflight_zip_metadata(&mut file, max_entries, max_metadata_bytes)
    }

    #[test]
    fn h3_zip_preflight_returns_exact_footer_and_construction_floor() {
        let bytes = stored_zip(&[("a.txt", b"abc")]);
        let result = preflight_fixture_result(&bytes, 1, 1024).unwrap();
        assert_eq!(result.archive_offset, 0);
        assert_eq!(result.footer_end, bytes.len() as u64);
        assert_eq!(result.scan_floor, 0);

        let mut with_trailing = bytes;
        let footer_end = with_trailing.len() as u64;
        with_trailing.extend_from_slice(b"trailing bytes hidden from construction");
        let result = preflight_fixture_result(&with_trailing, 1, 1024).unwrap();
        assert_eq!(result.footer_end, footer_end);
        assert_eq!(result.scan_floor, 0);
    }

    #[test]
    fn h3_zip_preflight_floor_includes_metadata_and_initial_eocd_window() {
        let mut bytes = b"S".repeat(3_000);
        bytes.extend(stored_zip(&[("a.txt", b"abc")]));
        let result = preflight_fixture_result(&bytes, 1, 1024).unwrap();
        assert_eq!(result.archive_offset, 3_000);
        assert_eq!(result.footer_end, bytes.len() as u64);
        assert_eq!(result.scan_floor, result.footer_end - 2_048);

        let mut bytes = stored_zip(&[("a.txt", b"abc")]);
        let eocd = standard_eocd_offset(&bytes);
        let central_size = u32::from_le_bytes(bytes[eocd + 12..eocd + 16].try_into().unwrap());
        bytes.splice(eocd..eocd, vec![b'X'; 3_000]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 12..eocd + 16].copy_from_slice(&(central_size + 3_000).to_le_bytes());
        let result = preflight_fixture_result(&bytes, 1, 4_096).unwrap();
        assert_eq!(result.footer_end, bytes.len() as u64);
        assert_eq!(result.scan_floor, 38);
    }

    #[test]
    fn h3_zip_bounded_reader_enforces_construction_floor_and_footer() {
        let bytes: Vec<u8> = (0..32).collect();
        let (mut reader, _construction_complete) =
            BoundedZipReader::new(std::io::Cursor::new(bytes), 8, 24);

        let mut buffer = [0u8; 1];
        assert_eq!(
            reader.read(&mut buffer).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            reader.seek(SeekFrom::Start(7)).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            reader.seek(SeekFrom::Start(25)).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert!(reader.seek(SeekFrom::Current(-9)).is_err());
        assert!(reader.seek(SeekFrom::End(1)).is_err());
        assert_eq!(reader.seek(SeekFrom::End(-2)).unwrap(), 22);

        reader.seek(SeekFrom::Start(8)).unwrap();
        let mut crossing = [0u8; 17];
        assert_eq!(
            reader.read(&mut crossing).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(reader.stream_position().unwrap(), 8);
        let mut within = [0u8; 16];
        reader.read_exact(&mut within).unwrap();
        assert_eq!(within, std::array::from_fn(|index| (index + 8) as u8));
    }

    #[test]
    fn h3_zip_bounded_reader_allows_local_data_only_after_construction() {
        let bytes: Vec<u8> = (0..32).collect();
        let (mut reader, construction_complete) =
            BoundedZipReader::new(std::io::Cursor::new(bytes), 8, 24);

        Arc::clone(&construction_complete).store(true, Ordering::Release);
        reader.seek(SeekFrom::Start(0)).unwrap();
        let mut local_data = [0u8; 8];
        reader.read_exact(&mut local_data).unwrap();
        assert_eq!(local_data, std::array::from_fn(|index| index as u8));

        reader.seek(SeekFrom::Start(24)).unwrap();
        let mut empty = [];
        reader.read_exact(&mut empty).unwrap();
        let mut past_footer = [0u8; 1];
        assert!(reader.read(&mut past_footer).is_err());
        assert!(reader.seek(SeekFrom::Start(25)).is_err());
        assert_eq!(reader.seek(SeekFrom::End(0)).unwrap(), 24);
    }

    #[test]
    fn h3_zip_preflight_accepts_normal_archive() {
        let bytes = stored_zip(&[("a.txt", b"abc")]);
        preflight_fixture(&bytes, 1, 1024).unwrap();
    }

    #[test]
    fn h3_zip_preflight_accepts_empty_archive_at_zero_limits() {
        let bytes = stored_zip(&[]);
        preflight_fixture(&bytes, 0, 0).unwrap();
    }

    #[test]
    fn h3_zip_preflight_rejects_standard_eocd_oversized_entry_count() {
        let mut bytes = stored_zip(&[("a", b""), ("b", b"")]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 8..eocd + 10].copy_from_slice(&3u16.to_le_bytes());
        bytes[eocd + 10..eocd + 12].copy_from_slice(&3u16.to_le_bytes());

        let error = preflight_fixture(&bytes, 2, 1024).unwrap_err();
        assert_eq!(error, "Archive exceeds entry limit");
    }

    #[test]
    fn h3_zip_preflight_rejects_zip64_oversized_entry_count() {
        let bytes = zip64_archive(stored_zip(&[]), 100_001);

        let error = preflight_fixture(&bytes, 100_000, 1024).unwrap_err();
        assert_eq!(error, "Archive exceeds entry limit");
    }

    #[test]
    fn h3_zip_preflight_rejects_oversized_declared_central_size() {
        let mut bytes = stored_zip(&[]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 12..eocd + 16].copy_from_slice(&65u32.to_le_bytes());

        let error = preflight_fixture(&bytes, 0, 64).unwrap_err();
        assert_eq!(error, "Archive exceeds metadata limit");
    }

    #[test]
    fn h3_zip_preflight_rejects_understated_central_size() {
        let mut bytes = stored_zip(&[("a", b"")]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 12..eocd + 16].copy_from_slice(&45u32.to_le_bytes());

        let error = preflight_fixture(&bytes, 1, 1024).unwrap_err();
        assert!(error.contains("central directory"), "{error}");
    }

    #[test]
    fn h3_zip_preflight_accepts_exact_entry_count() {
        let bytes = stored_zip(&[("a", b""), ("b", b"")]);
        preflight_fixture(&bytes, 2, 1024).unwrap();
    }

    #[test]
    fn h3_zip_preflight_accepts_metadata_at_exact_limit() {
        let bytes = stored_zip(&[("a", b"")]);
        preflight_fixture(&bytes, 1, 47).unwrap();

        let error = preflight_fixture(&bytes, 1, 46).unwrap_err();
        assert_eq!(error, "Archive exceeds metadata limit");
    }

    #[test]
    fn h3_zip_preflight_rejects_multi_disk_eocd() {
        let mut bytes = stored_zip(&[]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 4..eocd + 6].copy_from_slice(&1u16.to_le_bytes());

        let error = preflight_fixture(&bytes, 0, 1024).unwrap_err();
        assert!(error.contains("disk"), "{error}");
    }

    #[test]
    fn h3_zip_preflight_rejects_mismatched_entry_counts() {
        let mut bytes = stored_zip(&[("a", b""), ("b", b"")]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 8..eocd + 10].copy_from_slice(&1u16.to_le_bytes());

        let error = preflight_fixture(&bytes, 2, 1024).unwrap_err();
        assert!(error.contains("count"), "{error}");
    }

    #[test]
    fn h3_zip_preflight_rejects_central_fields_outside_declared_directory() {
        let mut bytes = stored_zip(&[("a", b"")]);
        let eocd = standard_eocd_offset(&bytes);
        let central = usize::try_from(u32::from_le_bytes(
            bytes[eocd + 16..eocd + 20].try_into().unwrap(),
        ))
        .unwrap();
        bytes[central + 28..central + 30].copy_from_slice(&u16::MAX.to_le_bytes());

        let error = preflight_fixture(&bytes, 1, 1024).unwrap_err();
        assert_eq!(error, "Central directory header exceeds declared boundary");
    }

    #[test]
    fn h3_zip_preflight_rejects_invalid_central_header_signature() {
        let mut bytes = stored_zip(&[("a", b"")]);
        let eocd = standard_eocd_offset(&bytes);
        let central = usize::try_from(u32::from_le_bytes(
            bytes[eocd + 16..eocd + 20].try_into().unwrap(),
        ))
        .unwrap();
        bytes[central] = b'X';

        let error = preflight_fixture(&bytes, 1, 1024).unwrap_err();
        assert!(error.contains("signature"), "{error}");
    }

    #[test]
    fn h3_zip_preflight_rejects_unchecked_local_header_offset() {
        let mut bytes = stored_zip(&[("a", b"")]);
        let eocd = standard_eocd_offset(&bytes);
        let central = usize::try_from(u32::from_le_bytes(
            bytes[eocd + 16..eocd + 20].try_into().unwrap(),
        ))
        .unwrap();
        bytes[central + 42..central + 46].copy_from_slice(&1_000u32.to_le_bytes());

        let error = preflight_fixture(&bytes, 1, 1024).unwrap_err();
        assert!(error.contains("offset"), "{error}");
    }

    fn empty_zip32_with_digital_signature() -> Vec<u8> {
        let mut bytes = Vec::with_capacity(28);
        bytes.extend_from_slice(b"PK\x05\x05\x00\x00");
        bytes.extend_from_slice(b"PK\x05\x06");
        bytes.extend_from_slice(&0u16.to_le_bytes()); // disk number
        bytes.extend_from_slice(&0u16.to_le_bytes()); // central-directory disk
        bytes.extend_from_slice(&0u16.to_le_bytes()); // entries on disk
        bytes.extend_from_slice(&0u16.to_le_bytes()); // total entries
        bytes.extend_from_slice(&6u32.to_le_bytes()); // central-directory size
        bytes.extend_from_slice(&0u32.to_le_bytes()); // central-directory offset
        bytes.extend_from_slice(&0u16.to_le_bytes()); // comment length
        bytes
    }

    #[test]
    fn h3_zip_empty_with_digital_signature_extracts_without_entries() {
        let bytes = empty_zip32_with_digital_signature();
        let preflight = preflight_fixture_result(&bytes, 0, 6).unwrap();
        assert_eq!(preflight.archive_offset, 0);
        assert_eq!(preflight.expected_construction_offset, 6);

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        let dest = d.path().join("out");
        fs::write(&path, &bytes).unwrap();
        extract_zip_with_metadata_limit(&path, &dest, 0, 0, 6).unwrap();

        let output_entries = if dest.exists() {
            fs::read_dir(&dest).unwrap().count()
        } else {
            0
        };
        assert_eq!(output_entries, 0);
    }

    #[test]
    fn h3_zip_preflight_allows_trailing_central_digital_signature() {
        let original = stored_zip(&[("a", b"")]);
        let eocd = standard_eocd_offset(&original);
        let central_size = u32::from_le_bytes(original[eocd + 12..eocd + 16].try_into().unwrap());
        let mut bytes = Vec::with_capacity(original.len() + 6);
        bytes.extend_from_slice(&original[..eocd]);
        bytes.extend_from_slice(b"PK\x05\x05\x00\x00");
        bytes.extend_from_slice(&original[eocd..]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 12..eocd + 16].copy_from_slice(&(central_size + 6).to_le_bytes());

        preflight_fixture(&bytes, 1, 1024).unwrap();
    }

    #[test]
    fn h3_zip_preflight_accepts_prepended_sfx_data() {
        let mut bytes = b"stub".to_vec();
        bytes.extend(stored_zip(&[("a", b"abc")]));
        preflight_fixture(&bytes, 1, 1024).unwrap();
    }

    #[test]
    fn h3_zip_preflight_rejects_other_eocd_inside_accepted_comment() {
        let mut bytes = stored_zip(&[]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 20..eocd + 22].copy_from_slice(&22u16.to_le_bytes());
        let mut fake = [0u8; 22];
        fake[..4].copy_from_slice(b"PK\x05\x06");
        fake[4..6].copy_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&fake);

        let error = preflight_fixture(&bytes, 0, 1024).unwrap_err();
        assert_eq!(error, "Ambiguous ZIP EOCD candidates");
    }

    #[test]
    fn h3_zip_preflight_fails_closed_when_no_eocd_validates() {
        let mut bytes = [0u8; 22];
        bytes[..4].copy_from_slice(b"PK\x05\x06");
        bytes[4..6].copy_from_slice(&1u16.to_le_bytes());

        let error = preflight_fixture(&bytes, 0, 1024).unwrap_err();
        assert!(error.contains("disk"), "{error}");
    }

    #[test]
    fn h3_zip_preflight_accepts_valid_zip64_archive() {
        let bytes = zip64_archive(stored_zip(&[("a", b"")]), 1);
        preflight_fixture(&bytes, 1, 1024).unwrap();
    }

    #[test]
    fn h3_zip_fake_empty_eocd_after_real_archive_extracts_real_file() {
        let original = stored_zip(&[("real.txt", b"real data")]);
        let mut bytes = original.clone();
        let mut fake = [0u8; 22];
        fake[..4].copy_from_slice(b"PK\x05\x06");
        fake[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&fake);

        assert_eq!(preflight_fixture(&bytes, 1, 1024).unwrap(), 0);

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        let dest = d.path().join("out");
        fs::write(&path, &bytes).unwrap();
        extract_zip_with_limits(&path, &dest, 1, 9).unwrap();
        assert_eq!(fs::read(dest.join("real.txt")).unwrap(), b"real data");
    }

    #[test]
    fn h3_zip_partial_zip64_sentinel_rejects_before_construction() {
        let original = stored_zip(&[("a.txt", b"abc")]);
        let original_eocd = standard_eocd_offset(&original);
        let central_size = u32::from_le_bytes(
            original[original_eocd + 12..original_eocd + 16]
                .try_into()
                .unwrap(),
        );
        let central_offset = u32::from_le_bytes(
            original[original_eocd + 16..original_eocd + 20]
                .try_into()
                .unwrap(),
        );
        let mut bytes = zip64_archive(original, 1);
        let standard = standard_eocd_offset(&bytes);
        bytes[standard + 8..standard + 10].copy_from_slice(&u16::MAX.to_le_bytes());
        bytes[standard + 10..standard + 12].copy_from_slice(&1u16.to_le_bytes());
        bytes[standard + 12..standard + 16].copy_from_slice(&central_size.to_le_bytes());
        bytes[standard + 16..standard + 20].copy_from_slice(&central_offset.to_le_bytes());

        let error = preflight_fixture(&bytes, 1, 1024).unwrap_err();
        assert_eq!(error, "Unsupported partial ZIP64 sentinel");

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        let dest = d.path().join("out");
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            extract_zip_with_limits(&path, &dest, 1, 3).unwrap_err(),
            "Unsupported partial ZIP64 sentinel"
        );
        assert!(!dest.exists(), "rejection must precede extraction");
    }

    #[test]
    fn h3_zip_over_cap_zip64_with_embedded_older_eocd_rejects_before_construction() {
        // The malicious ZIP64 record starts at archive offset zero. An older,
        // valid empty SFX archive is embedded immediately before the locator;
        // its comment spans the locator and the newer sentinel EOCD.
        let metadata_cap = 64u64;
        let extensible_len = 80usize;
        let locator = ZIP64_EOCD_FIXED_SIZE as usize + extensible_len;
        let embedded_eocd = locator - 22;
        let newest_eocd = locator + 20;
        let file_len = newest_eocd + 22;
        let mut bytes = vec![0u8; file_len];

        bytes[..4].copy_from_slice(b"PK\x06\x06");
        bytes[4..12].copy_from_slice(&(44u64 + extensible_len as u64).to_le_bytes());
        bytes[12..14].copy_from_slice(&45u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&45u16.to_le_bytes());

        bytes[embedded_eocd..embedded_eocd + 4].copy_from_slice(b"PK\x05\x06");
        bytes[embedded_eocd + 16..embedded_eocd + 20]
            .copy_from_slice(&u32::try_from(embedded_eocd).unwrap().to_le_bytes());
        bytes[embedded_eocd + 20..embedded_eocd + 22]
            .copy_from_slice(&u16::try_from(file_len - locator).unwrap().to_le_bytes());

        bytes[locator..locator + 4].copy_from_slice(b"PK\x06\x07");
        bytes[locator + 16..locator + 20].copy_from_slice(&1u32.to_le_bytes());

        bytes[newest_eocd..newest_eocd + 4].copy_from_slice(b"PK\x05\x06");
        bytes[newest_eocd + 8..newest_eocd + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[newest_eocd + 12..newest_eocd + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[newest_eocd + 16..newest_eocd + 20].copy_from_slice(&u32::MAX.to_le_bytes());

        let error = preflight_fixture(&bytes, 0, metadata_cap).unwrap_err();
        assert_eq!(error, "Ambiguous ZIP EOCD candidates");

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        let dest = d.path().join("out");
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            extract_zip_with_metadata_limit(&path, &dest, 0, 0, metadata_cap).unwrap_err(),
            "Ambiguous ZIP EOCD candidates"
        );
        assert!(!dest.exists(), "rejection must precede extraction");
    }

    #[test]
    fn h3_zip_preflight_rejects_multi_disk_zip64_locator() {
        let mut bytes = zip64_archive(stored_zip(&[]), 0);
        let standard = standard_eocd_offset(&bytes);
        let locator = standard - 20;
        bytes[locator + 16..locator + 20].copy_from_slice(&2u32.to_le_bytes());

        let error = preflight_fixture(&bytes, 0, 1024).unwrap_err();
        assert!(error.contains("disk"), "{error}");
    }

    #[test]
    fn h3_zip_preflight_rejects_zip64_extensible_sector_over_metadata_limit() {
        let bytes = zip64_archive_with_layout(stored_zip(&[]), 0, 0, 5);

        let error = preflight_fixture(&bytes, 0, 4).unwrap_err();
        assert_eq!(error, "Archive exceeds metadata limit");
    }

    #[test]
    fn h3_zip_preflight_accepts_zip64_extensible_sector_at_metadata_limit() {
        let bytes = zip64_archive_with_layout(stored_zip(&[]), 0, 0, 4);
        preflight_fixture(&bytes, 0, 4).unwrap();
    }

    #[test]
    fn h3_zip_preflight_accepts_fixed_zip64_record_at_zero_metadata_limit() {
        let bytes = zip64_archive(stored_zip(&[]), 0);
        preflight_fixture(&bytes, 0, 0).unwrap();
    }

    #[test]
    fn h3_zip_preflight_accepts_sfx_zip64_with_extensible_sector_and_extracts() {
        let bytes = zip64_archive_with_layout(stored_zip(&[("a.txt", b"abc")]), 1, 10, 3);
        assert_eq!(preflight_fixture(&bytes, 1, 64).unwrap(), 10);

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        let dest = d.path().join("out");
        fs::write(&path, &bytes).unwrap();
        extract_zip_with_limits(&path, &dest, 1, 3).unwrap();
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"abc");
    }

    #[test]
    fn h3_zip_preflight_finds_zip64_signature_across_scan_chunks() {
        let bytes = zip64_archive_with_layout(
            stored_zip(&[("a.txt", b"abc")]),
            1,
            10,
            ZIP64_SCAN_BUFFER_SIZE - 53,
        );
        assert_eq!(preflight_fixture(&bytes, 1, 8192).unwrap(), 10);
    }

    #[test]
    fn h3_zip_rejects_newer_fake_zip64_record_before_construction() {
        let original = stored_zip(&[("a.txt", b"abc")]);
        let zip64 = 10 + standard_eocd_offset(&original);
        let mut bytes = zip64_archive_with_layout(original, 1, 10, 56);
        let fake = zip64 + 56;
        assert_eq!(&bytes[fake..fake + 4], &[0; 4]);
        bytes[fake..fake + 4].copy_from_slice(b"PK\x06\x06");
        bytes[fake + 4..fake + 12].copy_from_slice(&44u64.to_le_bytes());
        let error = preflight_fixture(&bytes, 1, 56).unwrap_err();
        assert_eq!(error, "Ambiguous ZIP64 EOCD candidates");

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        let dest = d.path().join("out");
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            extract_zip_with_limits(&path, &dest, 1, 3).unwrap_err(),
            "Ambiguous ZIP64 EOCD candidates"
        );
        assert!(!dest.exists(), "rejection must precede extraction");
    }

    #[test]
    fn h3_zip_preflight_ignores_coincidental_zip64_locator_before_standard_eocd() {
        let original = stored_zip(&[("a", b"")]);
        let eocd = standard_eocd_offset(&original);
        let central_size = u32::from_le_bytes(original[eocd + 12..eocd + 16].try_into().unwrap());
        let mut bytes = Vec::with_capacity(original.len() + 20);
        bytes.extend_from_slice(&original[..eocd]);
        bytes.extend_from_slice(b"PK\x06\x07");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&original[eocd..]);
        let eocd = standard_eocd_offset(&bytes);
        bytes[eocd + 12..eocd + 16].copy_from_slice(&(central_size + 20).to_le_bytes());

        preflight_fixture(&bytes, 1, 1024).unwrap();
    }

    #[test]
    fn h3_zip_zero_remaining_rejects_nonempty_entry_without_writing_it() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip_with_understated_sizes(
                &[("first.bin", b"abcd"), ("second.bin", b"efgh")],
                &[3, 1],
            ),
        )
        .unwrap();
        let dest = d.path().join("out");

        let error = extract_zip_with_limits(&path, &dest, 10, 4).unwrap_err();

        assert_eq!(error, "Archive exceeds extraction limit");
        assert_eq!(fs::read(dest.join("first.bin")).unwrap(), b"abcd");
        assert!(fs::read(dest.join("second.bin")).unwrap().is_empty());
    }

    #[test]
    fn h3_zip_empty_entry_succeeds_at_exact_remaining_limit() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip(&[("first.bin", b"abcd"), ("empty.bin", b"")]),
        )
        .unwrap();
        let dest = d.path().join("out");

        extract_zip_with_limits(&path, &dest, 10, 4).unwrap();

        assert_eq!(fs::read(dest.join("first.bin")).unwrap(), b"abcd");
        assert!(fs::read(dest.join("empty.bin")).unwrap().is_empty());
    }

    #[test]
    fn h3_zip_deflated_exact_limit_succeeds_with_understated_metadata() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            deflated_zip_with_understated_sizes(&[("data.bin", b"abcdefgh")], &[1]),
        )
        .unwrap();
        let dest = d.path().join("out");

        extract_zip_with_limits(&path, &dest, 10, 8).unwrap();

        assert_eq!(fs::read(dest.join("data.bin")).unwrap(), b"abcdefgh");
    }

    #[test]
    fn h3_zip_entry_limit_rejects_before_extraction() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip(&[("first.txt", b"a"), ("second.txt", b"b")]),
        )
        .unwrap();
        let dest = d.path().join("out");

        let error = extract_zip_with_limits(&path, &dest, 1, 20).unwrap_err();

        assert_eq!(error, "Archive exceeds entry limit");
        assert!(
            !dest.exists(),
            "entry count must be checked before extraction"
        );
    }

    #[test]
    fn h3_zip_declared_size_sum_rejects_before_extraction() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip(&[("first.txt", b"abc"), ("second.txt", b"def")]),
        )
        .unwrap();
        let dest = d.path().join("out");

        let error = extract_zip_with_limits(&path, &dest, 10, 5).unwrap_err();

        assert_eq!(error, "Archive exceeds extraction limit");
        assert!(
            !dest.exists(),
            "declared sizes must be rejected before extraction"
        );
    }

    #[test]
    fn h3_zip_rejects_actual_bytes_over_limit_when_metadata_understates_size() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip_with_understated_sizes(&[("data.bin", b"12345678")], &[1]),
        )
        .unwrap();

        let error = extract_zip_with_limits(&path, &d.path().join("out"), 10, 5).unwrap_err();

        assert_eq!(error, "Archive exceeds extraction limit");
    }

    #[test]
    fn h3_zip_aggregates_actual_bytes_across_understated_entries() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip_with_understated_sizes(
                &[("first.bin", b"abcd"), ("second.bin", b"wxyz")],
                &[1, 1],
            ),
        )
        .unwrap();
        let dest = d.path().join("out");

        let error = extract_zip_with_limits(&path, &dest, 10, 7).unwrap_err();

        assert_eq!(error, "Archive exceeds extraction limit");
        let first = fs::read(dest.join("first.bin")).unwrap();
        let second = fs::read(dest.join("second.bin")).unwrap();
        assert_eq!(first.len(), 4);
        assert_eq!(second.len(), 3);
        assert_eq!(first.len() + second.len(), 7);
        assert_eq!(first, b"abcd");
        assert_eq!(second, b"wxy");
    }

    #[test]
    fn h3_zip_exact_limit_succeeds_with_understated_metadata() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip_with_understated_sizes(
                &[("first.bin", b"abcd"), ("second.bin", b"wxyz")],
                &[1, 1],
            ),
        )
        .unwrap();
        let dest = d.path().join("out");

        extract_zip_with_limits(&path, &dest, 10, 8).unwrap();

        assert_eq!(fs::read(dest.join("first.bin")).unwrap(), b"abcd");
        assert_eq!(fs::read(dest.join("second.bin")).unwrap(), b"wxyz");
    }

    #[test]
    fn h3_zip_never_writes_beyond_actual_byte_limit() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("fixture.zip");
        fs::write(
            &path,
            stored_zip_with_understated_sizes(&[("data.bin", b"0123456789")], &[1]),
        )
        .unwrap();
        let dest = d.path().join("out");

        let error = extract_zip_with_limits(&path, &dest, 10, 4).unwrap_err();

        assert_eq!(error, "Archive exceeds extraction limit");
        assert_eq!(fs::read(dest.join("data.bin")).unwrap(), b"0123");
    }

    #[test]
    fn registry_values() {
        assert_eq!(
            icon_path("\"C:\\Program Files\\TestApp\\TestApp.exe\",0").unwrap(),
            PathBuf::from("C:\\Program Files\\TestApp\\TestApp.exe")
        );
        assert!(guid("{12345678-1234-1234-ABCD-123456789012}"));
        assert!(!guid("/x evil"));
    }
    #[test]
    fn feed_and_tracks() {
        let value = serde_json::json!({"tag":"v1.2.0-beta.1","notes_markdown":"Real notes","published_at":"2026-11-04T00:00:00Z","html_url":"https://github.com/owner/test-app/releases/tag/v1.2.0-beta.1","prerelease":true,"assets":[{"name":"test-app-windows-x64.msi","size_bytes":123,"download_url":"https://github.com/owner/test-app/releases/download/v1.2.0-beta.1/test-app-windows-x64.msi","sha256":"abcd"},{"name":"bad.msi","download_url":"https://github.com/other/repo/releases/download/v1/bad.msi"}]});
        let r = parse_release(&value, "owner/test-app", true).unwrap();
        assert_eq!(
            r.assets.len(),
            0,
            "invalid supplied digest must not be trusted"
        );
        let valid = value.to_string().replace("abcd", &"a".repeat(64));
        let r = parse_release(
            &serde_json::from_str(&valid).unwrap(),
            "owner/test-app",
            true,
        )
        .unwrap();
        assert_eq!(r.assets.len(), 1);
        assert_eq!(r.assets[0].size, 123);
        assert!(select_asset(&r, "msi").is_some());
        let mut s = Settings::default();
        assert!(!matches_track(&r, &s, "test-app"));
        s.tracks.insert("test-app".into(), "nightly".into());
        assert!(matches_track(&r, &s, "test-app"));
        s.tracks.insert("test-app".into(), "pinned".into());
        s.pinned.insert("test-app".into(), r.tag.clone());
        assert!(matches_track(&r, &s, "test-app"));
    }

    #[test]
    fn stable_track_never_selects_prereleases_even_when_global_toggle_is_on() {
        let r = Release {
            tag: "v2.0.0-rc.1".into(),
            notes: String::new(),
            published_at: String::new(),
            url: String::new(),
            prerelease: true,
            assets: vec![],
        };
        let mut s = Settings {
            prereleases: true,
            ..Settings::default()
        };
        s.tracks.insert("test-app".into(), "stable".into());
        assert!(!matches_track(&r, &s, "test-app"));
    }

    #[test]
    fn feed_requires_boolean_prerelease_flag() {
        let value = serde_json::json!({"tag":"v1.0.0","assets":[],"published_at":"","html_url":"","notes_markdown":"","prerelease":"yes"});
        assert!(parse_release(&value, "owner/test-app", true).is_err());
    }
    fn write_package_zip(path: &Path, entries: &[(&str, &[u8])]) {
        fs::write(path, stored_zip(entries)).unwrap();
    }

    fn release_tag(tag: &str) -> Release {
        let mut value = release(&[]);
        value.tag = tag.into();
        value
    }

    fn write_managed_manifest(root: &Path, files: &[&str], dirs: &[&str]) {
        fs::create_dir_all(root).unwrap();
        fs::write(
            root.join(MARKER),
            serde_json::to_vec(&serde_json::json!({
                "id": "test-app",
                "owner": "xinghe-launcher",
                "version": "v1.0.0",
                "manifest_version": 2,
                "files": files,
                "dirs": dirs,
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(root.join("TestApp.exe"), b"inert fixture").unwrap();
    }

    fn installed_fixture(root: &Path) -> Installed {
        Installed {
            version: "v1.0.0".into(),
            exe: root.join("TestApp.exe"),
            root: root.to_owned(),
            kind: "portable".into(),
            product_code: None,
            managed: true,
        }
    }

    fn write_raw_manifest(root: &Path, value: Value) {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join(MARKER), serde_json::to_vec(&value).unwrap()).unwrap();
        fs::write(root.join("TestApp.exe"), b"inert fixture").unwrap();
    }

    fn uninstalled_paths(base: &Path, id: &str) -> Vec<PathBuf> {
        let prefix = format!(".{id}-uninstalled-");
        fs::read_dir(base)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
            })
            .collect()
    }

    fn create_directory_link(link: &Path, target: &Path) {
        #[cfg(windows)]
        {
            let output = std::process::Command::new("cmd")
                .args(["/D", "/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "junction fixture failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    fn managed_uninstall_fixture(base: &Path) -> Installed {
        let root = base.join("test-app");
        write_managed_manifest(
            &root,
            &["TestApp.exe", MARKER, "data/managed.txt", "missing.txt"],
            &["data", "data/nested", "empty", "missing-dir"],
        );
        fs::create_dir_all(root.join("data/nested")).unwrap();
        fs::write(root.join("data/managed.txt"), b"managed").unwrap();
        fs::write(root.join("data/user.txt"), b"user").unwrap();
        fs::create_dir_all(root.join("unknown/empty")).unwrap();
        fs::write(root.join("unknown/keep.txt"), b"unknown").unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        installed_fixture(&root)
    }

    fn tree_snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn collect(path: &Path, relative: PathBuf, snapshot: &mut BTreeMap<PathBuf, Vec<u8>>) {
            let metadata = fs::symlink_metadata(path).unwrap();
            if metadata.file_type().is_symlink() {
                snapshot.insert(
                    relative,
                    format!("link:{}", fs::read_link(path).unwrap().display()).into_bytes(),
                );
            } else {
                #[cfg(windows)]
                let reparse = {
                    use std::os::windows::fs::MetadataExt;
                    metadata.file_attributes()
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                        != 0
                };
                #[cfg(not(windows))]
                let reparse = false;
                if reparse {
                    snapshot.insert(relative, b"reparse".to_vec());
                } else if metadata.is_dir() {
                    snapshot.insert(relative.clone(), Vec::new());
                    for entry in fs::read_dir(path).unwrap() {
                        let entry = entry.unwrap();
                        collect(&entry.path(), relative.join(entry.file_name()), snapshot);
                    }
                } else {
                    snapshot.insert(relative, fs::read(path).unwrap());
                }
            }
        }
        let mut snapshot = BTreeMap::new();
        collect(root, PathBuf::new(), &mut snapshot);
        snapshot
    }

    #[test]
    fn h4_portable_update_preserves_user_config_empty_dirs_and_previous_root() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        fs::create_dir(&base).unwrap();
        let old_zip = d.path().join("old.zip");
        write_package_zip(
            &old_zip,
            &[
                ("TestApp.exe", b"old executable"),
                ("data/managed.txt", b"old managed"),
            ],
        );
        let mut settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };
        let app = app_fixture();
        let (installed, preserved) =
            portable(&old_zip, &app, &release_tag("v1.0.0"), &settings).unwrap();
        assert!(preserved.is_empty());
        fs::create_dir_all(installed.root.join("data/empty-user")).unwrap();
        fs::create_dir(installed.root.join("empty-user")).unwrap();
        fs::write(installed.root.join("user-config.json"), b"user config").unwrap();
        fs::write(installed.root.join("data/user.txt"), b"nested user data").unwrap();

        let new_zip = d.path().join("new.zip");
        write_package_zip(
            &new_zip,
            &[
                ("TestApp.exe", b"new executable"),
                ("data/managed.txt", b"new managed"),
                ("data/new.txt", b"new package file"),
            ],
        );
        settings.install_dir = installed.root.clone();
        let (updated, preserved) =
            portable(&new_zip, &app, &release_tag("v2.0.0"), &settings).unwrap();
        assert_eq!(preserved.len(), 1);
        let previous = &preserved[0];
        assert_eq!(previous, &base.join(".test-app-previous"));

        assert_eq!(fs::read(updated.exe).unwrap(), b"new executable");
        assert_eq!(
            fs::read(updated.root.join("data/managed.txt")).unwrap(),
            b"new managed"
        );
        assert_eq!(
            fs::read(updated.root.join("user-config.json")).unwrap(),
            b"user config"
        );
        assert_eq!(
            fs::read(updated.root.join("data/user.txt")).unwrap(),
            b"nested user data"
        );
        assert!(updated.root.join("empty-user").is_dir());
        assert!(updated.root.join("data/empty-user").is_dir());
        assert_eq!(
            fs::read(previous.join("TestApp.exe")).unwrap(),
            b"old executable"
        );
        assert_eq!(
            fs::read(previous.join("data/managed.txt")).unwrap(),
            b"old managed"
        );
        assert_eq!(
            fs::read(previous.join("user-config.json")).unwrap(),
            b"user config"
        );
        assert_eq!(
            fs::read(previous.join("data/user.txt")).unwrap(),
            b"nested user data"
        );
        assert!(previous.join("empty-user").is_dir());
        assert!(previous.join("data/empty-user").is_dir());
        let manifest: Value =
            serde_json::from_slice(&fs::read(updated.root.join(MARKER)).unwrap()).unwrap();
        assert_eq!(manifest["manifest_version"], 2);
        assert_eq!(
            manifest["files"],
            serde_json::json!([MARKER, "TestApp.exe", "data/managed.txt", "data/new.txt",])
        );
        assert_eq!(manifest["dirs"], serde_json::json!(["data"]));
    }

    #[test]
    fn h4_portable_update_unknown_file_collision_fails_before_live_rename() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        fs::create_dir(&base).unwrap();
        let old_zip = d.path().join("old.zip");
        write_package_zip(&old_zip, &[("TestApp.exe", b"old executable")]);
        let mut settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };
        let app = app_fixture();
        let (installed, _) = portable(&old_zip, &app, &release_tag("v1.0.0"), &settings).unwrap();
        fs::write(installed.root.join("collision.bin"), b"user-owned").unwrap();
        let before = tree_snapshot(&installed.root);

        let new_zip = d.path().join("new.zip");
        write_package_zip(
            &new_zip,
            &[
                ("TestApp.exe", b"new executable"),
                ("collision.bin", b"package-owned"),
            ],
        );
        settings.install_dir = installed.root.clone();
        let result = portable(&new_zip, &app, &release_tag("v2.0.0"), &settings);

        assert!(
            result.is_err(),
            "unknown/package file collision must fail closed"
        );
        assert_eq!(tree_snapshot(&installed.root), before);
        assert!(!base.join(".test-app-previous").exists());
    }

    #[test]
    fn h4_portable_update_rejects_user_file_ancestor_collision_before_live_rename() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        fs::create_dir(&base).unwrap();
        let old_zip = d.path().join("old.zip");
        write_package_zip(&old_zip, &[("TestApp.exe", b"old executable")]);
        let mut settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };
        let app = app_fixture();
        let (installed, _) = portable(&old_zip, &app, &release_tag("v1.0.0"), &settings).unwrap();
        fs::write(installed.root.join("collision"), b"user file").unwrap();
        let before = tree_snapshot(&installed.root);

        let new_zip = d.path().join("new.zip");
        write_package_zip(
            &new_zip,
            &[
                ("TestApp.exe", b"new executable"),
                ("collision/package.txt", b"package file below user file"),
            ],
        );
        settings.install_dir = installed.root.clone();

        assert!(portable(&new_zip, &app, &release_tag("v2.0.0"), &settings).is_err());
        assert_eq!(tree_snapshot(&installed.root), before);
        assert!(!base.join(".test-app-previous").exists());
    }

    #[test]
    fn h4_portable_update_rejects_package_file_ancestor_collision_before_live_rename() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        fs::create_dir(&base).unwrap();
        let old_zip = d.path().join("old.zip");
        write_package_zip(&old_zip, &[("TestApp.exe", b"old executable")]);
        let mut settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };
        let app = app_fixture();
        let (installed, _) = portable(&old_zip, &app, &release_tag("v1.0.0"), &settings).unwrap();
        fs::create_dir(installed.root.join("collision")).unwrap();
        fs::write(installed.root.join("collision/user.txt"), b"user tree").unwrap();
        let before = tree_snapshot(&installed.root);

        let new_zip = d.path().join("new.zip");
        write_package_zip(
            &new_zip,
            &[
                ("TestApp.exe", b"new executable"),
                ("collision", b"package file above user tree"),
            ],
        );
        settings.install_dir = installed.root.clone();

        assert!(portable(&new_zip, &app, &release_tag("v2.0.0"), &settings).is_err());
        assert_eq!(tree_snapshot(&installed.root), before);
        assert!(!base.join(".test-app-previous").exists());
    }

    #[test]
    fn h4_portable_legacy_update_installs_fresh_and_preserves_complete_old_tree() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        let root = base.join("test-app");
        fs::create_dir_all(root.join("data")).unwrap();
        fs::write(root.join("collision.txt"), b"old user file").unwrap();
        fs::write(
            root.join(MARKER),
            br#"{"id":"test-app","owner":"xinghe-launcher"}"#,
        )
        .unwrap();
        fs::write(root.join("TestApp.exe"), b"legacy executable").unwrap();
        fs::write(root.join("data/user.txt"), b"legacy user data").unwrap();
        let before = tree_snapshot(&root);
        let package = d.path().join("new.zip");
        write_package_zip(
            &package,
            &[
                ("TestApp.exe", b"fresh executable"),
                ("data", b"new package file collides with old directory"),
                (
                    "collision.txt/new.txt",
                    b"new package tree collides with old file",
                ),
            ],
        );
        let settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };

        let (updated, preserved) =
            portable(&package, &app_fixture(), &release_tag("v2.0.0"), &settings).unwrap();
        assert_eq!(preserved.len(), 1);
        let previous = &preserved[0];
        assert_eq!(previous, &base.join(".test-app-previous"));

        assert_eq!(fs::read(updated.exe).unwrap(), b"fresh executable");
        assert_eq!(
            fs::read(root.join("data")).unwrap(),
            b"new package file collides with old directory"
        );
        assert_eq!(
            fs::read(root.join("collision.txt/new.txt")).unwrap(),
            b"new package tree collides with old file"
        );
        assert_eq!(tree_snapshot(previous), before);
        assert!(!previous.join("collision.txt/new.txt").exists());
    }

    #[test]
    fn h4_portable_recovery_quarantines_owned_backup_without_deleting_it() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path();
        let root = base.join("test-app");
        let backup = base.join(".test-app-previous");
        for (path, executable) in [
            (&root, b"current".as_slice()),
            (&backup, b"backup".as_slice()),
        ] {
            fs::create_dir(path).unwrap();
            fs::write(
                path.join(MARKER),
                br#"{"id":"test-app","owner":"xinghe-launcher"}"#,
            )
            .unwrap();
            fs::write(path.join("TestApp.exe"), executable).unwrap();
        }
        let root_before = tree_snapshot(&root);
        let backup_before = tree_snapshot(&backup);

        recover_portable(base, &app_fixture()).unwrap();

        assert_eq!(tree_snapshot(&root), root_before);
        assert!(!backup.exists());
        let quarantines: Vec<_> = fs::read_dir(base)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".test-app-quarantine-"))
            })
            .collect();
        assert_eq!(quarantines.len(), 1);
        assert_eq!(tree_snapshot(&quarantines[0]), backup_before);
    }

    #[test]
    fn h4_portable_uninstall_rejects_missing_or_legacy_manifest_without_touching_root() {
        for legacy in [false, true] {
            let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let root = d.path().join("test-app");
            fs::create_dir(&root).unwrap();
            fs::write(root.join("TestApp.exe"), b"inert fixture").unwrap();
            fs::write(root.join("user.txt"), b"user").unwrap();
            if legacy {
                fs::write(
                    root.join(MARKER),
                    br#"{"id":"test-app","owner":"xinghe-launcher","version":"v1.0.0"}"#,
                )
                .unwrap();
            }
            let before = tree_snapshot(&root);

            assert!(uninstall_portable(&installed_fixture(&root), "test-app").is_err());

            assert_eq!(tree_snapshot(&root), before);
            assert!(uninstalled_paths(d.path(), "test-app").is_empty());
        }
    }

    #[test]
    fn h4_portable_uninstall_rejects_executable_outside_root_without_touching_either() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = d.path().join("test-app");
        write_managed_manifest(&root, &["TestApp.exe", MARKER], &[]);
        let outside = d.path().join("outside.exe");
        fs::write(&outside, b"outside sentinel").unwrap();
        let mut installed = installed_fixture(&root);
        installed.exe = outside.clone();
        let before = tree_snapshot(&root);

        assert!(uninstall_portable(&installed, "test-app").is_err());

        assert_eq!(tree_snapshot(&root), before);
        assert_eq!(fs::read(outside).unwrap(), b"outside sentinel");
        assert!(uninstalled_paths(d.path(), "test-app").is_empty());
    }

    #[test]
    fn h4_portable_uninstall_deletes_only_managed_files_and_empty_dirs() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let installed = managed_uninstall_fixture(d.path());
        let base = d.path().to_owned();

        let removal = uninstall_portable(&installed, "test-app").unwrap();

        assert!(!installed.root.exists());
        assert_eq!(removal.preserved.parent(), Some(base.as_path()));
        assert!(
            removal
                .preserved
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| { name.starts_with(".test-app-uninstalled-") })
        );
        assert!(
            removal.warning.as_deref().is_some_and(|warning| {
                warning.to_ascii_lowercase().contains("managed cleanup")
            })
        );
        assert!(!removal.preserved.join("TestApp.exe").exists());
        assert!(!removal.preserved.join(MARKER).exists());
        assert!(!removal.preserved.join("data/managed.txt").exists());
        assert!(!removal.preserved.join("missing.txt").exists());
        assert!(!removal.preserved.join("data/nested").exists());
        assert!(!removal.preserved.join("empty").exists());
        assert!(!removal.preserved.join("missing-dir").exists());
        assert_eq!(
            fs::read(removal.preserved.join("data/user.txt")).unwrap(),
            b"user"
        );
        assert_eq!(
            fs::read(removal.preserved.join("unknown/keep.txt")).unwrap(),
            b"unknown"
        );
        assert!(removal.preserved.join("unknown/empty").is_dir());
    }

    #[test]
    fn h4_portable_uninstall_complete_cleanup_has_no_warning() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = d.path().join("test-app");
        write_managed_manifest(&root, &["TestApp.exe", MARKER], &["empty"]);
        fs::create_dir(root.join("empty")).unwrap();

        let removal = uninstall_portable(&installed_fixture(&root), "test-app").unwrap();

        assert_eq!(removal.warning, None);
        assert!(removal.preserved.is_dir());
        assert_eq!(fs::read_dir(&removal.preserved).unwrap().count(), 0);
    }

    #[test]
    fn h4_portable_manifest_rejects_invalid_paths_versions_types_and_duplicates() {
        let outside = "outside.txt";
        let cases = [
            (
                "parent",
                serde_json::json!(["TestApp.exe", MARKER, "../outside.txt"]),
            ),
            (
                "absolute",
                serde_json::json!(["TestApp.exe", MARKER, "/outside.txt"]),
            ),
            (
                "backslash",
                serde_json::json!(["TestApp.exe", MARKER, "data\\file.txt"]),
            ),
            (
                "colon",
                serde_json::json!(["TestApp.exe", MARKER, "C:/outside.txt"]),
            ),
            (
                "nul",
                serde_json::json!(["TestApp.exe", MARKER, "data/\u{0}file.txt"]),
            ),
            ("empty", serde_json::json!(["TestApp.exe", MARKER, ""])),
            (
                "empty-segment",
                serde_json::json!(["TestApp.exe", MARKER, "data//file.txt"]),
            ),
            (
                "dot",
                serde_json::json!(["TestApp.exe", MARKER, "./file.txt"]),
            ),
            (
                "duplicate-file",
                serde_json::json!(["TestApp.exe", MARKER, "data/file.txt", "data/file.txt"]),
            ),
            (
                "duplicate-across-sets",
                serde_json::json!(["TestApp.exe", MARKER, "data/file.txt"]),
            ),
            (
                "file-ancestor",
                serde_json::json!(["TestApp.exe", MARKER, "data", "data/file.txt"]),
            ),
        ];
        for (name, files) in cases {
            let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let root = d.path().join("test-app");
            let dirs = match name {
                "duplicate-across-sets" => serde_json::json!(["data/file.txt"]),
                "file-ancestor" => serde_json::json!([]),
                _ => serde_json::json!(["data"]),
            };
            write_raw_manifest(
                &root,
                serde_json::json!({
                    "id": "test-app",
                    "owner": "xinghe-launcher",
                    "version": "v1.0.0",
                    "manifest_version": 2,
                    "files": files,
                    "dirs": dirs,
                }),
            );
            fs::write(d.path().join(outside), b"outside sentinel").unwrap();
            let before = tree_snapshot(&root);

            let result = uninstall_portable(&installed_fixture(&root), "test-app");

            assert!(
                result.is_err(),
                "invalid manifest case {name} must fail closed"
            );
            assert_eq!(tree_snapshot(&root), before, "case {name}");
            assert_eq!(
                fs::read(d.path().join(outside)).unwrap(),
                b"outside sentinel"
            );
            assert!(uninstalled_paths(d.path(), "test-app").is_empty());
        }

        for version in [
            serde_json::json!(1),
            serde_json::json!(3),
            serde_json::json!("2"),
            serde_json::json!(null),
        ] {
            let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let root = d.path().join("test-app");
            write_raw_manifest(
                &root,
                serde_json::json!({
                    "id": "test-app",
                    "owner": "xinghe-launcher",
                    "version": "v1.0.0",
                    "manifest_version": version,
                    "files": ["TestApp.exe", MARKER],
                    "dirs": [],
                }),
            );
            let before = tree_snapshot(&root);
            assert!(uninstall_portable(&installed_fixture(&root), "test-app").is_err());
            assert_eq!(tree_snapshot(&root), before);
        }
    }

    #[test]
    fn h4_portable_manifest_rejects_marker_directory_oversize_and_excess_count() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let marker_root = d.path().join("test-app");
        write_raw_manifest(
            &marker_root,
            serde_json::json!({
                "id": "test-app",
                "owner": "xinghe-launcher",
                "version": "v1.0.0",
                "manifest_version": 2,
                "files": ["TestApp.exe"],
                "dirs": [MARKER],
            }),
        );
        let error = uninstall_portable(&installed_fixture(&marker_root), "test-app").unwrap_err();
        assert!(
            error.contains("ownership marker cannot be a directory"),
            "{error}"
        );

        let large_root = d.path().join("large-case/test-app");
        fs::create_dir_all(&large_root).unwrap();
        fs::write(large_root.join("TestApp.exe"), b"inert").unwrap();
        let mut oversized = Vec::new();
        oversized.resize(MAX_MANIFEST_BYTES as usize + 1, b' ');
        oversized.extend_from_slice(br#"{"id":"test-app","owner":"xinghe-launcher"}"#);
        fs::write(large_root.join(MARKER), oversized).unwrap();
        assert_eq!(
            uninstall_portable(&installed_fixture(&large_root), "test-app").unwrap_err(),
            "Package ownership marker exceeds the size limit"
        );

        let count_root = d.path().join("count-case/test-app");
        let mut files = Vec::with_capacity(MAX_MANIFEST_PATHS + 2);
        files.resize(MAX_MANIFEST_PATHS + 1, "x");
        files.push(MARKER);
        write_managed_manifest(&count_root, &files, &[]);
        assert_eq!(
            uninstall_portable(&installed_fixture(&count_root), "test-app").unwrap_err(),
            "Package manifest exceeds the path count limit"
        );
    }

    #[test]
    fn h4_portable_uninstall_rejects_managed_link_and_never_touches_target() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let outside = d.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"outside sentinel").unwrap();
        let root = d.path().join("test-app");
        write_managed_manifest(&root, &["TestApp.exe", MARKER], &["data"]);
        create_directory_link(&root.join("data"), &outside);
        let before = tree_snapshot(&root);

        assert!(uninstall_portable(&installed_fixture(&root), "test-app").is_err());

        assert_eq!(tree_snapshot(&root), before);
        assert_eq!(
            fs::read(outside.join("keep.txt")).unwrap(),
            b"outside sentinel"
        );
        assert!(uninstalled_paths(d.path(), "test-app").is_empty());
    }

    #[test]
    fn h4_portable_update_rejects_unknown_link_and_never_touches_target() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let outside = d.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"outside sentinel").unwrap();
        let old_zip = d.path().join("old.zip");
        write_package_zip(&old_zip, &[("TestApp.exe", b"old")]);
        let mut settings = Settings {
            install_dir: d.path().join("apps"),
            ..Settings::default()
        };
        let (installed, _) =
            portable(&old_zip, &app_fixture(), &release_tag("v1.0.0"), &settings).unwrap();
        create_directory_link(&installed.root.join("user-link"), &outside);
        let before = tree_snapshot(&installed.root);
        let base = installed.root.parent().unwrap().to_owned();
        let new_zip = d.path().join("new.zip");
        write_package_zip(&new_zip, &[("TestApp.exe", b"new")]);
        settings.install_dir = installed.root.clone();

        assert!(portable(&new_zip, &app_fixture(), &release_tag("v2.0.0"), &settings).is_err());

        assert_eq!(tree_snapshot(&installed.root), before);
        assert_eq!(
            fs::read(outside.join("keep.txt")).unwrap(),
            b"outside sentinel"
        );
        assert!(!base.join(".test-app-previous").exists());
    }

    #[test]
    fn h4_portable_uninstall_and_recovery_reject_link_roots() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let outside = d.path().join("outside");
        write_managed_manifest(&outside, &["TestApp.exe", MARKER], &[]);
        let root_link = d.path().join("test-app");
        create_directory_link(&root_link, &outside);
        let outside_before = tree_snapshot(&outside);

        assert!(uninstall_portable(&installed_fixture(&root_link), "test-app").is_err());

        let backup_link = d.path().join(".test-app-previous");
        fs::remove_dir(root_link).unwrap();
        create_directory_link(&backup_link, &outside);
        assert!(recover_portable(d.path(), &app_fixture()).is_err());
        assert!(!d.path().join("test-app").exists());
        assert_eq!(tree_snapshot(&outside), outside_before);
    }

    #[cfg(windows)]
    #[test]
    fn h4r_b_uninstall_quarantine_lock_failure_is_specific_and_retry_succeeds() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ,
        };

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let installed = managed_uninstall_fixture(d.path());
        let before = tree_snapshot(&installed.root);
        let locked_root = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&installed.root)
            .unwrap();

        let error = uninstall_portable(&installed, "test-app").unwrap_err();

        assert!(
            error.contains("Could not quarantine portable installation"),
            "{error}"
        );
        assert_eq!(tree_snapshot(&installed.root), before);
        assert!(uninstalled_paths(d.path(), "test-app").is_empty());
        drop(locked_root);

        let removal = uninstall_portable(&installed, "test-app").unwrap();

        assert!(!installed.root.exists());
        assert!(removal.preserved.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn h4_portable_cleanup_failure_retains_quarantine_and_warning() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let quarantine = d.path().join(".test-app-uninstalled-fixture");
        write_managed_manifest(&quarantine, &["TestApp.exe", MARKER, "locked.txt"], &[]);
        fs::write(quarantine.join("locked.txt"), b"locked managed").unwrap();
        let locked_managed = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(quarantine.join("locked.txt"))
            .unwrap();
        let PackageManifest::Managed(manifest) = read_manifest(&quarantine, "test-app").unwrap()
        else {
            unreachable!();
        };

        let removal = finish_quarantine(&quarantine, &manifest);

        assert!(
            removal
                .warning
                .as_deref()
                .is_some_and(|warning| { warning.to_ascii_lowercase().contains("locked.txt") })
        );
        assert!(removal.preserved.join("locked.txt").is_file());
        assert!(!removal.preserved.join("TestApp.exe").exists());
        drop(locked_managed);
    }

    #[test]
    fn h4_portable_archive_marker_is_replaced_by_launcher_v2_manifest() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let package = d.path().join("package.zip");
        write_package_zip(
            &package,
            &[
                ("TestApp.exe", b"new"),
                (
                    MARKER,
                    br#"{"id":"attacker","owner":"someone-else","manifest_version":99}"#,
                ),
            ],
        );
        let settings = Settings {
            install_dir: d.path().join("apps"),
            ..Settings::default()
        };

        let (installed, _) =
            portable(&package, &app_fixture(), &release_tag("v1.0.0"), &settings).unwrap();

        assert!(owned(&installed.root, "test-app"));
        let marker: Value =
            serde_json::from_slice(&fs::read(installed.root.join(MARKER)).unwrap()).unwrap();
        assert_eq!(marker["manifest_version"], 2);
        assert_eq!(marker["id"], "test-app");
        assert_eq!(marker["owner"], "xinghe-launcher");
    }

    #[test]
    fn portable_update_preserves_root() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = d.path().join("test.zip");
        write_package_zip(&path, &[("TestApp.exe", b"test fixture; not executable")]);
        let mut s = Settings {
            install_dir: d.path().join("apps"),
            ..Settings::default()
        };
        let a = app_fixture();
        let (installed, _) = portable(&path, &a, &release(&[]), &s).unwrap();
        assert!(installed.exe.is_file());
        assert!(owned(&installed.root, "test-app"));
        s.install_dir = installed.root.clone();
        let (updated, preserved) = portable(&path, &a, &release(&[]), &s).unwrap();
        assert_eq!(installed.root, updated.root);
        assert_eq!(preserved.len(), 1);
        assert_eq!(
            fs::read(preserved[0].join("TestApp.exe")).unwrap(),
            b"test fixture; not executable"
        );
    }
    #[test]
    fn interrupted_portable_swap_restores_owned_backup_when_final_root_is_missing() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path();
        let backup = base.join(".test-app-previous");
        fs::create_dir(&backup).unwrap();
        fs::write(
            backup.join(MARKER),
            br#"{"id":"test-app","owner":"xinghe-launcher"}"#,
        )
        .unwrap();
        fs::write(backup.join("test-app.exe"), b"inert fixture").unwrap();
        recover_portable(base, &app_fixture()).unwrap();
        assert!(base.join("test-app").join("test-app.exe").is_file());
        assert!(!backup.exists());
    }

    #[test]
    fn discovery_drops_removed_app_entries() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = d.path().join("removed-app");
        fs::create_dir(&root).unwrap();
        let exe = root.join("removed-app.exe");
        fs::write(&exe, b"inert fixture").unwrap();
        let mut state = State::default();
        state.installed.insert(
            "removed-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: exe.clone(),
                root: root.clone(),
                kind: "portable".into(),
                product_code: None,
                managed: true,
            },
        );

        let found = discover(&state, |result| result).installed;
        assert!(!found.contains_key("removed-app"));
        assert!(root.is_dir());
        assert_eq!(fs::read(&exe).unwrap(), b"inert fixture".to_vec());
    }

    #[test]
    fn portable_recovery_uses_a_custom_saved_parent() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("custom");
        fs::create_dir(&base).unwrap();
        let root = base.join("test-app");
        let backup = base.join(".test-app-previous");
        fs::create_dir(&backup).unwrap();
        fs::write(
            backup.join(MARKER),
            br#"{"id":"test-app","owner":"xinghe-launcher","version":"v1.0.0"}"#,
        )
        .unwrap();
        fs::write(backup.join("test-app.exe"), b"inert").unwrap();

        recover_portable(&base, &app_fixture()).unwrap();
        assert!(root.join("test-app.exe").is_file());
        assert!(!backup.exists());
    }

    #[test]
    fn interrupted_portable_swap_rejects_unowned_root_or_backup_without_touching_either() {
        for unowned_name in ["test-app", ".test-app-previous"] {
            let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let base = d.path();
            for root_name in ["test-app", ".test-app-previous"] {
                let root = base.join(root_name);
                fs::create_dir(&root).unwrap();
                let id = if root_name == unowned_name {
                    "some-other-app"
                } else {
                    "test-app"
                };
                fs::write(
                    root.join(MARKER),
                    serde_json::json!({"id": id, "owner": "xinghe-launcher"}).to_string(),
                )
                .unwrap();
                fs::write(root.join("TestApp.exe"), root_name.as_bytes()).unwrap();
            }
            let root_before = tree_snapshot(&base.join("test-app"));
            let backup_before = tree_snapshot(&base.join(".test-app-previous"));

            assert!(recover_portable(base, &app_fixture()).is_err());

            assert_eq!(tree_snapshot(&base.join("test-app")), root_before);
            assert_eq!(
                tree_snapshot(&base.join(".test-app-previous")),
                backup_before
            );
        }
    }
    fn h4r_a_write_owned(root: &Path, id: &str, exe_name: &str, executable: &[u8]) {
        fs::create_dir_all(root).unwrap();
        fs::write(
            root.join(MARKER),
            serde_json::to_vec(&serde_json::json!({
                "id": id,
                "owner": OWNER,
                "version": "v1.0.0",
                "manifest_version": 2,
                "files": [exe_name, MARKER],
                "dirs": [],
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(root.join(exe_name), executable).unwrap();
    }

    #[test]
    fn h4r_a_msi_install_outcome_keeps_recovery_separate_from_preserved_paths() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let app = app_fixture();
        let installed = Installed {
            version: "v2.0.0".into(),
            exe: d.path().join("TestApp.exe"),
            root: d.path().join("test-app"),
            kind: "msi".into(),
            product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
            managed: false,
        };
        let quarantine = d.path().join(".other-app-quarantine-123");
        let discovery = DiscoveryResult {
            installed: BTreeMap::from([(app.id.clone(), installed.clone())]),
            recovery: vec![
                RecoveryNotice {
                    id: "other-app".into(),
                    preserved: vec![quarantine.clone()],
                    error: None,
                },
                RecoveryNotice {
                    id: "broken-app".into(),
                    preserved: Vec::new(),
                    error: Some("recovery failed".into()),
                },
            ],
            complete: true,
            confirmed_removed: BTreeSet::new(),
        };

        let (result, preserved, recovery) = msi_install_outcome(&app.id, discovery).unwrap();

        assert_eq!(result.version, installed.version);
        assert!(preserved.is_empty());
        assert_eq!(recovery.len(), 2);
        assert_eq!(recovery[0].preserved, vec![quarantine]);
        assert_eq!(recovery[1].error.as_deref(), Some("recovery failed"));
    }

    #[test]
    fn h4r_a_msi_detection_failure_keeps_recovery_notices() {
        let app = app_fixture();
        let quarantine = PathBuf::from("fixtures/apps/.other-app-quarantine-123");
        let discovery = DiscoveryResult {
            installed: BTreeMap::new(),
            recovery: vec![
                RecoveryNotice {
                    id: "other-app".into(),
                    preserved: vec![quarantine.clone()],
                    error: None,
                },
                RecoveryNotice {
                    id: "broken-app".into(),
                    preserved: Vec::new(),
                    error: Some("recovery failed".into()),
                },
            ],
            complete: true,
            confirmed_removed: BTreeSet::new(),
        };

        let error = msi_install_outcome(&app.id, discovery).unwrap_err();

        assert!(error.message.contains("no executable was detected"));
        assert_eq!(error.recovery.len(), 2);
        assert_eq!(error.recovery[0].preserved, vec![quarantine]);
        assert_eq!(error.recovery[1].error.as_deref(), Some("recovery failed"));
    }

    #[test]
    fn h4r_a_discovery_waits_for_portable_swap_and_reports_quarantine() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        let old_zip = d.path().join("old.zip");
        write_package_zip(&old_zip, &[("TestApp.exe", b"old executable")]);
        let app = app_fixture();
        let mut settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };
        let (installed, _) = portable(&old_zip, &app, &release_tag("v1.0.0"), &settings).unwrap();
        let root = installed.root.clone();
        let backup = base.join(".test-app-previous");
        let mut state = State::default();
        state.installed.insert(app.id.clone(), installed);
        let new_zip = d.path().join("new.zip");
        write_package_zip(&new_zip, &[("TestApp.exe", b"new executable")]);
        settings.install_dir = root.clone();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let update_root = root.clone();
        let app_for_update = app.clone();
        let update = thread::spawn(move || {
            let _mutation = PACKAGE_MUTATION.lock().unwrap_or_else(|e| e.into_inner());
            pause_package_rename_to_once(&update_root, release_rx);
            portable(&new_zip, &app_for_update, &release_tag("v2.0.0"), &settings)
        });

        // Wait until live -> previous has completed. The update remains paused
        // before promotion until this thread sends the release signal.
        let started = std::time::Instant::now();
        while !backup.is_dir() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "update did not reach the pre-promotion pause"
            );
            thread::yield_now();
        }
        assert!(!root.exists());
        let (tx, rx) = std::sync::mpsc::channel();
        let (blocked_tx, blocked_rx) = std::sync::mpsc::channel();
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        spawn_discover_catalog(state, vec![app.clone()], tx, blocked_tx, acquired_tx);
        let reached_lock = blocked_rx.recv_timeout(Duration::from_secs(5)).is_ok();
        assert!(reached_lock, "discovery did not wait for the package lock");
        assert!(
            rx.try_recv().is_err(),
            "discovery completed during the package swap"
        );
        assert!(backup.is_dir(), "discovery recovered mid-swap");
        release_tx
            .send(())
            .expect("update thread must be waiting for promotion release");
        let (updated, preserved) = update
            .join()
            .unwrap()
            .expect("portable update must succeed");
        acquired_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("discovery did not acquire the released package lock");
        let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();

        assert_eq!(preserved, vec![backup.clone()]);
        assert_eq!(fs::read(updated.exe).unwrap(), b"new executable");
        let Event::Discovered {
            installed,
            recovery,
            complete,
            confirmed_removed,
        } = event
        else {
            panic!("expected discovery result");
        };
        assert!(installed.contains_key(&app.id));
        assert!(complete);
        assert!(confirmed_removed.is_empty());
        assert_eq!(recovery.len(), 1);
        assert_eq!(recovery[0].id, app.id);
        assert_eq!(recovery[0].error, None);
        assert_eq!(recovery[0].preserved.len(), 1);
        let quarantine = &recovery[0].preserved[0];
        assert!(quarantine.is_dir());
        assert!(
            quarantine
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".test-app-quarantine-"))
        );
        assert_eq!(
            fs::read(quarantine.join("TestApp.exe")).unwrap(),
            b"old executable"
        );
        assert!(!backup.exists());
    }

    #[test]
    fn h4r_a_package_rename_pause_releases_when_sender_drops() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let source = d.path().join("source");
        let destination = d.path().join("destination");
        fs::write(&source, b"fixture").unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker_source = source.clone();
        let worker_destination = destination.clone();
        thread::spawn(move || {
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            pause_package_rename_to_once(&worker_destination, release_rx);
            drop(release_tx);
            let result = rename_package(&worker_source, &worker_destination);
            let _ = done_tx.send(result);
        });

        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("dropping the release sender must unblock package rename")
            .unwrap();
        assert_eq!(fs::read(destination).unwrap(), b"fixture");
    }

    #[test]
    fn h4r_a_rename_seam_fails_matching_destination_exact_times() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let source = d.path().join("source");
        let destination = d.path().join("destination");
        fs::write(&source, b"fixture").unwrap();
        fail_package_renames_to(&destination, 2);

        for _ in 0..2 {
            let error = rename_package(&source, &destination).unwrap_err();
            assert!(error.to_string().contains("injected"), "{error}");
            assert!(source.is_file());
            assert!(!destination.exists());
        }
        rename_package(&source, &destination).unwrap();
        assert_eq!(fs::read(destination).unwrap(), b"fixture");

        let other_source = d.path().join("other-source");
        let other_destination = d.path().join("other-destination");
        fs::write(&other_source, b"other").unwrap();
        fail_package_renames_to(&other_destination, 1);
        rename_package(&other_source, &d.path().join("unmatched")).unwrap();
        rename_package(&d.path().join("unmatched"), &other_destination).unwrap_err();
    }

    #[test]
    fn h4r_a_recovery_reports_only_new_quarantines() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let app = app_fixture();
        assert_eq!(recover_portable(d.path(), &app).unwrap(), None);

        let root = d.path().join("test-app");
        let backup = d.path().join(".test-app-previous");
        write_managed_manifest(&root, &["TestApp.exe", MARKER], &[]);
        write_managed_manifest(&backup, &["TestApp.exe", MARKER], &[]);
        fs::write(root.join("TestApp.exe"), b"current").unwrap();
        fs::write(backup.join("TestApp.exe"), b"backup").unwrap();
        let root_before = tree_snapshot(&root);

        let quarantine = recover_portable(d.path(), &app).unwrap().unwrap();

        assert_eq!(quarantine.parent(), Some(d.path()));
        assert!(
            quarantine
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".test-app-quarantine-"))
        );
        assert_eq!(tree_snapshot(&root), root_before);
        assert_eq!(fs::read(quarantine.join("TestApp.exe")).unwrap(), b"backup");
        assert!(!backup.exists());
        assert_eq!(recover_portable(d.path(), &app).unwrap(), None);

        let restore = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let restore_backup = restore.path().join(".test-app-previous");
        write_managed_manifest(&restore_backup, &["TestApp.exe", MARKER], &[]);
        assert_eq!(recover_portable(restore.path(), &app).unwrap(), None);
        assert!(restore.path().join("test-app/TestApp.exe").is_file());
        assert!(!restore_backup.exists());
    }

    #[test]
    fn h4r_a_successful_update_after_recovery_reports_both_preserved_locations() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path();
        let root = base.join("test-app");
        let old_backup = base.join(".test-app-previous");
        write_managed_manifest(&root, &["TestApp.exe", MARKER], &[]);
        write_managed_manifest(&old_backup, &["TestApp.exe", MARKER], &[]);
        fs::write(root.join("TestApp.exe"), b"current executable").unwrap();
        fs::write(old_backup.join("TestApp.exe"), b"interrupted backup").unwrap();
        let package = d.path().join("new.zip");
        write_package_zip(&package, &[("TestApp.exe", b"new executable")]);
        let settings = Settings {
            install_dir: base.to_owned(),
            ..Settings::default()
        };

        let (updated, preserved) =
            portable(&package, &app_fixture(), &release_tag("v2.0.0"), &settings).unwrap();

        assert_eq!(preserved.len(), 2);
        assert!(
            preserved[0]
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".test-app-quarantine-"))
        );
        assert_eq!(preserved[1], base.join(".test-app-previous"));
        assert_eq!(
            fs::read(preserved[0].join("TestApp.exe")).unwrap(),
            b"interrupted backup"
        );
        assert_eq!(
            fs::read(preserved[1].join("TestApp.exe")).unwrap(),
            b"current executable"
        );
        assert_eq!(fs::read(updated.exe).unwrap(), b"new executable");
    }

    #[test]
    fn h4r_a_discovery_reports_quarantine_and_error_notices_and_continues() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        fs::create_dir(&base).unwrap();
        let app = app_fixture();
        let mut other = app.clone();
        other.id = "other-app".into();
        other.technical_name = "Other App".into();
        let root = base.join("test-app");
        let backup = base.join(".test-app-previous");
        h4r_a_write_owned(&root, "test-app", "TestApp.exe", b"current");
        h4r_a_write_owned(&backup, "test-app", "TestApp.exe", b"backup");
        let other_root = base.join("other-app");
        let other_backup = base.join(".other-app-previous");
        h4r_a_write_owned(&other_root, "other-app", "other-app.exe", b"other current");
        h4r_a_write_owned(&other_backup, "wrong-app", "other-app.exe", b"unowned");
        let mut state = State::default();
        state
            .installed
            .insert(app.id.clone(), installed_fixture(&root));
        state.installed.insert(
            other.id.clone(),
            Installed {
                version: "v1.0.0".into(),
                exe: other_root.join("other-app.exe"),
                root: other_root.clone(),
                kind: "portable".into(),
                product_code: None,
                managed: true,
            },
        );

        let result = discover_catalog(&state, &[other.clone(), app.clone()]);

        assert!(result.installed.contains_key(&app.id));
        assert!(result.installed.contains_key(&other.id));
        assert_eq!(result.recovery.len(), 2);
        assert_eq!(result.recovery[0].id, other.id);
        assert!(result.recovery[0].preserved.is_empty());
        assert!(
            result.recovery[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("ownership marker"))
        );
        assert_eq!(result.recovery[1].id, app.id);
        assert_eq!(result.recovery[1].error, None);
        assert_eq!(result.recovery[1].preserved.len(), 1);
        assert!(result.recovery[1].preserved[0].is_dir());
        assert!(other_backup.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn h4r_a_windows_path_keys_use_ordinal_ignore_case_identity() {
        assert_ne!(path_key("ẞ.txt"), path_key("ß.txt"));
        assert_ne!(path_key("K.txt"), path_key("K.txt"));
        assert_eq!(path_key("Data/File.TXT"), path_key("data/file.txt"));
        assert!(path_key("A.txt") < path_key("B.txt"));
        let mut keys = BTreeSet::new();
        keys.insert(path_key("ẞ.txt"));
        keys.insert(path_key("ß.txt"));
        keys.insert(path_key("K.txt"));
        keys.insert(path_key("K.txt"));
        assert_eq!(keys.len(), 4);
    }

    #[cfg(not(windows))]
    #[test]
    fn h4r_a_non_windows_path_keys_remain_case_sensitive() {
        assert_ne!(path_key("Data/File.TXT"), path_key("data/file.txt"));
        let mut keys = BTreeSet::new();
        keys.insert(path_key("Data/File.TXT"));
        keys.insert(path_key("data/file.txt"));
        assert_eq!(keys.len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn h4r_a_windows_distinct_case_pairs_survive_managed_update() {
        for (managed, replacement, old_managed, new_managed, user) in [
            (
                "ẞ.txt",
                "ß.txt",
                b"old sharp".as_slice(),
                b"new sharp".as_slice(),
                b"user sharp".as_slice(),
            ),
            (
                "K.txt",
                "K.txt",
                b"old kelvin".as_slice(),
                b"new kelvin".as_slice(),
                b"user kelvin".as_slice(),
            ),
        ] {
            let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let base = d.path().join("apps");
            let old_zip = d.path().join("old.zip");
            write_package_zip(
                &old_zip,
                &[("TestApp.exe", b"old executable"), (managed, old_managed)],
            );
            let mut settings = Settings {
                install_dir: base.clone(),
                ..Settings::default()
            };
            let app = app_fixture();
            let (installed, _) =
                portable(&old_zip, &app, &release_tag("v1.0.0"), &settings).unwrap();
            fs::write(installed.root.join(replacement), user).unwrap();

            // A filesystem that aliases either pair must fail this test, not skip it.
            assert_eq!(fs::read(installed.root.join(managed)).unwrap(), old_managed);
            assert_eq!(fs::read(installed.root.join(replacement)).unwrap(), user);
            let names: BTreeSet<_> = fs::read_dir(&installed.root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            assert!(names.contains(managed) && names.contains(replacement));

            let new_zip = d.path().join("new.zip");
            write_package_zip(
                &new_zip,
                &[("TestApp.exe", b"new executable"), (managed, new_managed)],
            );
            settings.install_dir = installed.root.clone();
            let (updated, _) = portable(&new_zip, &app, &release_tag("v2.0.0"), &settings).unwrap();

            assert_eq!(fs::read(updated.root.join(managed)).unwrap(), new_managed);
            assert_eq!(fs::read(updated.root.join(replacement)).unwrap(), user);
        }
    }

    #[test]
    fn h4r_a_recovery_quarantine_is_named_in_later_update_error() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path();
        let root = base.join("test-app");
        let backup = base.join(".test-app-previous");
        write_managed_manifest(&root, &["TestApp.exe", MARKER], &[]);
        write_managed_manifest(&backup, &["TestApp.exe", MARKER], &[]);
        fs::write(root.join("TestApp.exe"), b"current executable").unwrap();
        fs::write(backup.join("TestApp.exe"), b"backup executable").unwrap();
        let root_before = tree_snapshot(&root);
        let package = d.path().join("no-executable.zip");
        write_package_zip(&package, &[("notes.txt", b"no executable")]);
        let settings = Settings {
            install_dir: base.to_owned(),
            ..Settings::default()
        };

        let error =
            portable(&package, &app_fixture(), &release_tag("v2.0.0"), &settings).unwrap_err();

        let quarantines: Vec<_> = fs::read_dir(base)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".test-app-quarantine-"))
            })
            .collect();
        assert_eq!(quarantines.len(), 1);
        assert!(
            error.contains(&quarantines[0].display().to_string()),
            "later update error must identify recovered data: {error}"
        );
        assert_eq!(tree_snapshot(&root), root_before);
        assert_eq!(
            fs::read(quarantines[0].join("TestApp.exe")).unwrap(),
            b"backup executable"
        );
    }

    fn h4r_a_path_with_utf16_len(length: usize) -> String {
        assert!(length > 0);
        let segment_count = (length + 1).div_ceil(256);
        let segment_units = length - (segment_count - 1);
        let base_length = segment_units / segment_count;
        let extra_units = segment_units % segment_count;
        let path = (0..segment_count)
            .map(|index| "a".repeat(base_length + usize::from(index < extra_units)))
            .collect::<Vec<_>>()
            .join("/");
        assert_eq!(path.encode_utf16().count(), length);
        assert!(path.split('/').all(|segment| !segment.is_empty()));
        path
    }

    #[test]
    fn h4r_a_manifest_path_bounds_accept_exact_limits() {
        let exact_length = h4r_a_path_with_utf16_len(32_767);
        ManagedManifest::from_paths(vec![MARKER.to_owned(), exact_length], vec![]).unwrap();

        let exact_segment_count = vec!["a"; 255].join("/");
        ManagedManifest::from_paths(vec![MARKER.to_owned(), exact_segment_count], vec![]).unwrap();

        let exact_segment_length = "a".repeat(255);
        ManagedManifest::from_paths(vec![MARKER.to_owned(), exact_segment_length], vec![]).unwrap();
    }

    #[test]
    fn h4r_a_manifest_path_bounds_reject_one_over_limits() {
        let over_length = h4r_a_path_with_utf16_len(32_768);
        let error =
            ManagedManifest::from_paths(vec![MARKER.to_owned(), over_length], vec![]).unwrap_err();
        assert!(error.contains("UTF-16"), "{error}");

        let over_segment_count = vec!["a"; 256].join("/");
        let error =
            ManagedManifest::from_paths(vec![MARKER.to_owned(), over_segment_count], vec![])
                .unwrap_err();
        assert!(error.contains("segment"), "{error}");

        let over_segment_length = "a".repeat(256);
        let error =
            ManagedManifest::from_paths(vec![MARKER.to_owned(), over_segment_length], vec![])
                .unwrap_err();
        assert!(
            error.contains("segment") && error.contains("UTF-16"),
            "{error}"
        );
    }

    #[test]
    fn h4r_a_manifest_bounded_json_depth_rejects_promptly() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = d.path().join("test-app");
        let deep_path = vec!["a"; 256].join("/");
        write_raw_manifest(
            &root,
            serde_json::json!({
                "id": "test-app",
                "owner": "xinghe-launcher",
                "version": "v1.0.0",
                "manifest_version": 2,
                "files": ["TestApp.exe", MARKER, deep_path],
                "dirs": [],
            }),
        );
        assert!(fs::metadata(root.join(MARKER)).unwrap().len() < 1024);

        let started = std::time::Instant::now();
        let error = read_manifest(&root, "test-app").unwrap_err();

        assert!(error.contains("segment"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2), "{error}");
    }

    #[test]
    fn h4r_a_manifest_file_ancestor_conflict_without_duplicate_directory_entry() {
        let error = ManagedManifest::from_paths(
            vec![
                MARKER.to_owned(),
                "data".into(),
                "data/nested/file.txt".into(),
            ],
            vec!["data/nested".into()],
        )
        .unwrap_err();
        assert!(error.contains("file/directory path conflict"), "{error}");
    }

    #[test]
    fn h4r_a_manifest_file_ancestor_conflict_with_intervening_sibling() {
        let error = ManagedManifest::from_paths(
            vec![
                MARKER.to_owned(),
                "data".into(),
                "data!".into(),
                "data/nested/file.txt".into(),
            ],
            vec!["data/nested".into()],
        )
        .unwrap_err();
        assert!(error.contains("file/directory path conflict"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn h4r_a_windows_reserved_superscript_aliases_rejected_by_manifest_and_scanner() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let archive = d.path().join("alias.zip");
        let output = d.path().join("out");
        for alias in ["COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³"] {
            for segment in [
                alias.to_owned(),
                alias.to_ascii_lowercase(),
                format!("{alias}.txt"),
            ] {
                assert!(!safe_manifest_segment(&segment), "{segment}");
                let error = validate_manifest_path(&segment).unwrap_err();
                assert!(error.contains("Unsafe package manifest path"), "{error}");
                assert!(
                    ManagedManifest::from_paths(vec![MARKER.to_owned(), segment.clone()], vec![],)
                        .is_err(),
                    "{alias}"
                );

                write_package_zip(&archive, &[(&segment, b"payload")]);
                let error = extract_zip(&archive, &output).unwrap_err();
                assert!(error.contains("Unsafe archive path"), "{segment}: {error}");
                assert!(
                    !output.exists(),
                    "archive rejection must precede extraction"
                );
            }
        }
    }

    fn h4r_b_install_old_managed(base: &Path, fixture_dir: &Path) -> Installed {
        fs::create_dir_all(base).unwrap();
        let package = fixture_dir.join("h4r_b-old.zip");
        write_package_zip(&package, &[("TestApp.exe", b"old executable")]);
        let settings = Settings {
            install_dir: base.to_owned(),
            ..Settings::default()
        };
        portable(&package, &app_fixture(), &release_tag("v1.0.0"), &settings)
            .unwrap()
            .0
    }

    fn h4r_b_preserved_slots(base: &Path, id: &str) -> Vec<PathBuf> {
        let prefix = format!(".{id}-");
        fs::read_dir(base)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
            })
            .collect()
    }

    #[test]
    fn h4r_b_promotion_failure_restores_old_root_and_retry_succeeds() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        let installed = h4r_b_install_old_managed(&base, d.path());
        let root = installed.root.clone();
        let backup = base.join(".test-app-previous");
        let old_tree = tree_snapshot(&root);
        let package = d.path().join("h4r_b-new.zip");
        write_package_zip(&package, &[("TestApp.exe", b"new executable")]);
        let settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };
        fail_package_renames_to(&root, 1);

        let error =
            portable(&package, &app_fixture(), &release_tag("v2.0.0"), &settings).unwrap_err();

        assert!(error.contains("Could not promote package"), "{error}");
        assert!(!error.contains("rollback also failed"), "{error}");
        assert_eq!(tree_snapshot(&root), old_tree);
        assert!(!backup.exists());
        assert!(h4r_b_preserved_slots(&base, "test-app").is_empty());

        let (updated, preserved) =
            portable(&package, &app_fixture(), &release_tag("v2.0.0"), &settings).unwrap();

        assert_eq!(preserved, vec![backup.clone()]);
        assert_eq!(fs::read(&updated.exe).unwrap(), b"new executable");
        assert_eq!(tree_snapshot(&backup), old_tree);
    }

    #[test]
    fn h4r_b_promotion_and_rollback_failure_retains_previous_root_until_recovery() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = d.path().join("apps");
        let installed = h4r_b_install_old_managed(&base, d.path());
        let root = installed.root.clone();
        let backup = base.join(".test-app-previous");
        let old_tree = tree_snapshot(&root);
        let package = d.path().join("h4r_b-new.zip");
        write_package_zip(&package, &[("TestApp.exe", b"new executable")]);
        let settings = Settings {
            install_dir: base.clone(),
            ..Settings::default()
        };
        fail_package_renames_to(&root, 2);

        let error =
            portable(&package, &app_fixture(), &release_tag("v2.0.0"), &settings).unwrap_err();

        assert!(error.contains("Could not promote package"), "{error}");
        assert!(error.contains("rollback also failed"), "{error}");
        assert!(error.contains(&backup.display().to_string()), "{error}");
        assert!(!root.exists());
        assert_eq!(tree_snapshot(&backup), old_tree);
        assert_eq!(
            h4r_b_preserved_slots(&base, "test-app"),
            vec![backup.clone()]
        );

        assert!(recover_portable(&base, &app_fixture()).unwrap().is_none());
        assert_eq!(tree_snapshot(&root), old_tree);
        assert!(!backup.exists());
        assert!(h4r_b_preserved_slots(&base, "test-app").is_empty());
    }

    #[cfg(windows)]
    #[test]
    #[allow(clippy::permissions_set_readonly_false)]
    fn h4r_b_read_only_managed_uninstall_quarantines_and_reports_retention() {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY;

        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let installed = managed_uninstall_fixture(d.path());
        let locked = installed.root.join("data/managed.txt");
        let mut permissions = fs::metadata(&locked).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&locked, permissions).unwrap();
        assert_ne!(
            fs::metadata(&locked).unwrap().file_attributes() & FILE_ATTRIBUTE_READONLY,
            0
        );

        let removal = uninstall_portable(&installed, "test-app").unwrap();

        assert!(!installed.root.exists());
        assert!(removal.preserved.is_dir());
        let retained = removal.preserved.join("data/managed.txt");
        assert!(retained.is_file());
        let retained_attributes = fs::metadata(&retained).unwrap().file_attributes();
        assert_ne!(retained_attributes & FILE_ATTRIBUTE_READONLY, 0);

        let mut permissions = fs::metadata(&retained).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&retained, permissions).unwrap();

        let warning = removal.warning.as_deref().unwrap_or_default();
        assert!(warning.contains("data/managed.txt"), "{warning}");
        assert!(!removal.preserved.join("TestApp.exe").exists());
        assert!(!removal.preserved.join(MARKER).exists());
    }

    #[test]
    fn h4r_b_marker_directory_has_a_dedicated_error() {
        let error = ManagedManifest::from_paths(vec!["TestApp.exe".into()], vec![MARKER.into()])
            .unwrap_err();
        assert_eq!(error, "Package ownership marker cannot be a directory");

        let missing = ManagedManifest::from_paths(vec!["TestApp.exe".into()], vec![]).unwrap_err();
        assert_eq!(
            missing,
            "Package manifest v2 must manage its ownership marker"
        );
    }

    #[test]
    fn cancelled_transfer_preserves_partial() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let p = d.path().join("partial");
        fs::write(&p, b"abc").unwrap();
        let control = TransferControl::default();
        control.cancelled.store(true, Ordering::Relaxed);
        assert!(
            transfer(
                &test_client().unwrap(),
                "http://127.0.0.1:1/unused",
                &p,
                6,
                &control,
                |_, _| {}
            )
            .is_err()
        );
        assert_eq!(fs::read(p).unwrap(), b"abc");
    }
    fn fixture(status: &str, headers: &str, body: &str) -> (String, thread::JoinHandle<String>) {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
            body.len()
        );
        let worker = thread::spawn(move || {
            let start = std::time::Instant::now();
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Accepted sockets inherit nonblocking mode on Windows.
                        // The fixture needs a blocking read so it can await the request.
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        let mut b = [0; 4096];
                        let n = stream.read(&mut b).unwrap();
                        stream.write_all(response.as_bytes()).unwrap();
                        return String::from_utf8_lossy(&b[..n]).to_string();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(start.elapsed() < Duration::from_secs(5));
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        (format!("http://{address}/asset"), worker)
    }
    fn fixture_with_responses(
        status: &str,
        headers: &str,
        body: &str,
        count: usize,
    ) -> (String, thread::JoinHandle<usize>) {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
            body.len()
        );
        let worker = thread::spawn(move || {
            let start = std::time::Instant::now();
            let mut requests = 0;
            while requests < count {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        let mut b = [0; 4096];
                        let n = stream.read(&mut b).unwrap();
                        stream.write_all(response.as_bytes()).unwrap();
                        requests += 1;
                        let _ = n;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(start.elapsed() < Duration::from_secs(5));
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            requests
        });
        (format!("http://{address}/asset"), worker)
    }

    #[test]
    fn repeated_short_responses_stop_after_bounded_attempts() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let p = d.path().join("partial");
        fs::write(&p, b"abc").unwrap();
        let (url, worker) = fixture_with_responses("200 OK", "", "abc", 4);

        let error = transfer(
            &test_client().unwrap(),
            &url,
            &p,
            6,
            &TransferControl::default(),
            |_, _| {},
        )
        .unwrap_err();

        assert!(error.contains("no progress"), "{error}");
        assert_eq!(worker.join().unwrap(), 4);
    }

    #[test]
    fn resumed_http() {
        for (status, header, body, ok) in [
            (
                "206 Partial Content",
                "Content-Range: bytes 3-5/6\r\n",
                "def",
                true,
            ),
            ("200 OK", "", "abcdef", true),
            (
                "206 Partial Content",
                "Content-Range: bytes 2-4/6\r\n",
                "cde",
                false,
            ),
            ("404 Not Found", "", "bad", false),
        ] {
            let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let p = d.path().join("partial");
            fs::write(&p, b"abc").unwrap();
            let (url, worker) = fixture(status, header, body);
            let result = transfer(
                &test_client().unwrap(),
                &url,
                &p,
                6,
                &TransferControl::default(),
                |_, _| {},
            );
            assert_eq!(result.is_ok(), ok, "{result:?}");
            assert!(
                worker
                    .join()
                    .unwrap()
                    .to_ascii_lowercase()
                    .contains("range: bytes=3-")
            );
            if ok {
                assert_eq!(fs::read(&p).unwrap(), b"abcdef");
            }
        }
    }

    #[test]
    fn unknown_size_resume_uses_content_range_total_and_completes_remaining_range() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let p = d.path().join("partial");
        fs::write(&p, b"abc").unwrap();
        let (url, worker) = fixture(
            "206 Partial Content",
            "Content-Range: bytes 3-5/100\r\n",
            "def",
        );
        let result = transfer(
            &test_client().unwrap(),
            &url,
            &p,
            0,
            &TransferControl::default(),
            |_, _| {},
        );
        assert!(
            result.is_err(),
            "a declared 100-byte object is incomplete after six bytes"
        );
        worker.join().unwrap();
    }

    #[test]
    fn unknown_size_resume_rejects_a_body_shorter_than_its_range() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let p = d.path().join("partial");
        fs::write(&p, b"abc").unwrap();
        let (url, worker) = fixture(
            "206 Partial Content",
            "Content-Range: bytes 3-9/100\r\n",
            "def",
        );
        assert!(
            transfer(
                &test_client().unwrap(),
                &url,
                &p,
                0,
                &TransferControl::default(),
                |_, _| {}
            )
            .is_err()
        );
        worker.join().unwrap();
    }
}
