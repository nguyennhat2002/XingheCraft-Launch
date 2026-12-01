use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, RwLock},
};

pub const LAUNCHER_ID: &str = "xinghe-launcher";
pub const DEFAULT_SELF_UPDATE_REPO: &str = "nguyennhat2002/XingheCraft-Launch";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogApp {
    pub id: String,
    pub name: String,
    pub technical_name: String,
    pub repo: String,
    pub tagline: String,
    pub description: String,
    pub color: [u8; 3],
    pub community: bool,
}

static CATALOG: OnceLock<RwLock<Arc<Vec<CatalogApp>>>> = OnceLock::new();

fn catalog_store() -> &'static RwLock<Arc<Vec<CatalogApp>>> {
    CATALOG.get_or_init(|| RwLock::new(Arc::new(Vec::new())))
}

pub fn catalog() -> Arc<Vec<CatalogApp>> {
    catalog_store()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

pub fn app(id: &str) -> Option<CatalogApp> {
    catalog().iter().find(|a| a.id == id).cloned()
}

pub fn set_catalog(apps: Vec<CatalogApp>) {
    *catalog_store()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(apps);
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    pub notes: String,
    pub published_at: String,
    pub url: String,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Installed {
    pub version: String,
    pub exe: PathBuf,
    pub root: PathBuf,
    pub kind: String,
    pub product_code: Option<String>,
    pub managed: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub view: String,
    pub sort: String,
    pub language: String,
    pub close_to_tray: bool,
    pub start_at_login: bool,
    pub automatic_checks: bool,
    pub auto_install: bool,
    pub notifications: bool,
    pub prereleases: bool,
    pub hide_community: bool,
    pub hidden: BTreeSet<String>,
    pub launches: BTreeMap<String, u32>,
    pub tracks: BTreeMap<String, String>,
    pub pinned: BTreeMap<String, String>,
    pub package_format: String,
    pub install_dir: PathBuf,
    pub self_update_repo: String,
    pub dismissed_notices: BTreeSet<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            view: "grid".into(),
            sort: "name".into(),
            language: "auto".into(),
            close_to_tray: true,
            start_at_login: false,
            automatic_checks: true,
            auto_install: false,
            notifications: true,
            prereleases: false,
            hide_community: false,
            hidden: BTreeSet::new(),
            launches: BTreeMap::new(),
            tracks: BTreeMap::new(),
            pinned: BTreeMap::new(),
            package_format: "msi".into(),
            install_dir: PathBuf::new(),
            self_update_repo: String::new(),
            dismissed_notices: BTreeSet::new(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    pub settings: Settings,
    pub installed: BTreeMap<String, Installed>,
    pub releases: BTreeMap<String, Release>,
    pub last_check: Option<i64>,
    pub pending_msi_removals: BTreeSet<String>,
}
pub fn data_dir() -> PathBuf {
    std::env::var_os("XINGHE_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("Xinghe Launcher")
        })
}
impl State {
    pub fn load(dir: &Path) -> Result<Self, String> {
        Self::load_with_catalog(dir, |id| app(id).is_some())
    }

    fn load_with_catalog(
        dir: &Path,
        is_catalog_app: impl Fn(&str) -> bool,
    ) -> Result<Self, String> {
        match std::fs::read(dir.join("state.json")) {
            Ok(bytes) => serde_json::from_slice::<Self>(&bytes)
                .map(|mut state| {
                    state.prune_removed_apps_with(&is_catalog_app);
                    state
                })
                .map_err(|e| format!("State is damaged and has been preserved: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn prune_removed_apps_with(&mut self, is_catalog_app: &impl Fn(&str) -> bool) {
        self.installed.retain(|id, _| is_catalog_app(id));
        self.releases.retain(|id, _| is_catalog_app(id));
        self.settings.hidden.retain(|id| is_catalog_app(id));
        self.settings.launches.retain(|id, _| is_catalog_app(id));
        self.settings
            .tracks
            .retain(|id, _| is_catalog_app(id) || id.as_str() == LAUNCHER_ID);
        self.settings
            .pinned
            .retain(|id, _| is_catalog_app(id) || id.as_str() == LAUNCHER_ID);
        self.pending_msi_removals.retain(|id| is_catalog_app(id));
    }
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let path = dir.join("state.json");
        if path.exists() && Self::load(dir).is_err() {
            let mut backup = tempfile::Builder::new()
                .prefix("state-damaged-")
                .suffix(".json")
                .tempfile_in(dir)
                .map_err(|e| e.to_string())?;
            backup
                .write_all(&std::fs::read(&path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            backup.as_file().sync_all().map_err(|e| e.to_string())?;
            backup.keep().map_err(|e| e.to_string())?;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut tmp, self).map_err(|e| e.to_string())?;
        tmp.as_file().sync_all().map_err(|e| e.to_string())?;
        tmp.persist(&path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        std::fs::File::open(dir)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}
pub fn version(s: &str) -> Option<semver::Version> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let s = &s[start..];
    semver::Version::parse(s).ok().or_else(|| {
        if s.split('.').count() == 2 {
            semver::Version::parse(&format!("{s}.0")).ok()
        } else {
            None
        }
    })
}
pub fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    Some(version(left)?.cmp_precedence(&version(right)?))
}
pub fn is_newer(latest: &str, current: &str) -> bool {
    compare_versions(latest, current) == Some(std::cmp::Ordering::Greater)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_versions_orders_stable_and_prerelease_versions() {
        use std::cmp::Ordering;
        assert_eq!(
            compare_versions("v1.10.0", "1.9.0"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_versions("2.0.0-rc.1", "2.0.0"),
            Some(Ordering::Less)
        );
        assert_eq!(compare_versions("garbage", "1.0.0"), None);
    }

    #[test]
    fn versions() {
        assert!(is_newer("v1.10.0", "1.9.0"));
        assert!(is_newer("release-v2.0.0", "2.0.0-rc.1"));
        assert!(!is_newer("2.0.0-beta.1", "2.0.0"));
        assert!(!is_newer("garbage", "1.0.0"));
        assert!(!is_newer("1.0.0+2", "1.0.0+1"));
        assert!(!is_newer("1.0.0+1", "1.0.0+2"));
    }
    #[test]
    fn state_load_prunes_removed_app_metadata() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state.settings.theme = "dark".into();
        state.settings.self_update_repo = "owner/launcher".into();
        state.installed.insert(
            "removed-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: d.path().join("removed-app.exe"),
                root: d.path().join("removed-app"),
                kind: "portable".into(),
                product_code: None,
                managed: true,
            },
        );
        state.releases.insert(
            "removed-app".into(),
            Release {
                tag: "v1.0.0".into(),
                notes: String::new(),
                published_at: String::new(),
                url: String::new(),
                prerelease: false,
                assets: vec![],
            },
        );
        state.settings.hidden.insert("removed-app".into());
        state.settings.launches.insert("removed-app".into(), 3);
        state.pending_msi_removals.insert("removed-app".into());
        state
            .settings
            .tracks
            .insert("removed-app".into(), "nightly".into());
        state
            .settings
            .pinned
            .insert("removed-app".into(), "v1.0.0".into());
        std::fs::write(
            d.path().join("state.json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();

        let loaded = State::load(d.path()).unwrap();
        assert!(loaded.installed.is_empty());
        assert!(loaded.releases.is_empty());
        assert!(loaded.settings.hidden.is_empty());
        assert!(loaded.settings.launches.is_empty());
        assert!(loaded.settings.tracks.is_empty());
        assert!(loaded.settings.pinned.is_empty());
        assert!(loaded.pending_msi_removals.is_empty());
        assert_eq!(loaded.settings.theme, "dark");
        assert_eq!(loaded.settings.self_update_repo, "owner/launcher");
    }

    #[test]
    fn m1_state_load_preserves_valid_pending_msi_removals_and_prunes_unknown_ids() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state.pending_msi_removals.insert("future-msi-app".into());
        state.pending_msi_removals.insert("unknown-msi-app".into());
        state.installed.insert(
            "future-msi-app".into(),
            Installed {
                version: "1.0.0".into(),
                exe: d.path().join("future-msi-app/TestApp.exe"),
                root: d.path().join("future-msi-app"),
                kind: "msi".into(),
                product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
                managed: false,
            },
        );
        state.save(d.path()).unwrap();

        let loaded = State::load_with_catalog(d.path(), |id| id == "future-msi-app").unwrap();

        assert_eq!(
            loaded.pending_msi_removals,
            BTreeSet::from(["future-msi-app".into()])
        );
        assert!(loaded.installed.contains_key("future-msi-app"));
        assert!(!loaded.pending_msi_removals.contains("unknown-msi-app"));
    }

    #[test]
    fn state_load_and_save_preserve_launcher_update_preferences() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state
            .settings
            .tracks
            .insert("xinghe-launcher".into(), "nightly".into());
        state
            .settings
            .pinned
            .insert("xinghe-launcher".into(), "v2.3.4".into());
        state.save(d.path()).unwrap();

        let loaded = State::load(d.path()).unwrap();
        assert_eq!(
            loaded
                .settings
                .tracks
                .get("xinghe-launcher")
                .map(String::as_str),
            Some("nightly")
        );
        assert_eq!(
            loaded
                .settings
                .pinned
                .get("xinghe-launcher")
                .map(String::as_str),
            Some("v2.3.4")
        );
        loaded.save(d.path()).unwrap();
        let reloaded = State::load(d.path()).unwrap();
        assert_eq!(
            reloaded
                .settings
                .tracks
                .get("xinghe-launcher")
                .map(String::as_str),
            Some("nightly")
        );
        assert_eq!(
            reloaded
                .settings
                .pinned
                .get("xinghe-launcher")
                .map(String::as_str),
            Some("v2.3.4")
        );
    }

    #[test]
    fn state_roundtrip_and_damage() {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut s = State::load(d.path()).unwrap();
        s.settings.theme = "dark".into();
        s.save(d.path()).unwrap();
        assert_eq!(State::load(d.path()).unwrap().settings.theme, "dark");
        std::fs::write(d.path().join("state.json"), b"broken").unwrap();
        assert!(State::load(d.path()).is_err());
        s.save(d.path()).unwrap();
        assert!(std::fs::read_dir(d.path()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("state-damaged-")
        }));
    }
}
