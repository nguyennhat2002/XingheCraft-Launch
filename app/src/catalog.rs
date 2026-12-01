use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use xinghe_launcher::model::{self, CatalogApp};

pub const MAX_CATALOG_BYTES: usize = 256 * 1024;
pub const MAX_APPS: usize = 128;
const MAX_NAME: usize = 80;
const MAX_TAGLINE: usize = 160;
const MAX_DESCRIPTION: usize = 2000;

pub fn url() -> String {
    format!(
        "https://raw.githubusercontent.com/{}/main/catalog.json",
        model::DEFAULT_SELF_UPDATE_REPO
    )
}

pub fn cache_path(dir: &Path) -> PathBuf {
    dir.join("catalog.json")
}

pub fn parse(bytes: &[u8]) -> Result<Vec<CatalogApp>, String> {
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(format!("Catalog exceeds {MAX_CATALOG_BYTES} bytes"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "Catalog is not UTF-8".to_owned())?;
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|error| format!("Catalog is not valid JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "Catalog root must be an object".to_owned())?;
    if object.get("schema").and_then(serde_json::Value::as_u64) != Some(1) {
        return Err("Catalog schema must be 1".to_owned());
    }
    let apps = object
        .get("apps")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "Catalog apps must be an array".to_owned())?;
    if apps.len() > MAX_APPS {
        return Err(format!("Catalog has more than {MAX_APPS} apps"));
    }
    let mut seen = BTreeSet::new();
    let mut parsed = Vec::with_capacity(apps.len());
    for (index, entry) in apps.iter().enumerate() {
        let app = parse_app(entry).map_err(|error| format!("apps[{index}]: {error}"))?;
        if !seen.insert(app.id.clone()) {
            return Err(format!("Duplicate app id {}", app.id));
        }
        parsed.push(app);
    }
    Ok(parsed)
}

fn parse_app(entry: &serde_json::Value) -> Result<CatalogApp, String> {
    let object = entry
        .as_object()
        .ok_or_else(|| "entry must be an object".to_owned())?;
    let id = text(object, "id", 64)?;
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        || !id
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return Err(format!("invalid id {id:?}"));
    }
    let name = text(object, "name", MAX_NAME)?;
    let technical_name = text(object, "technical_name", MAX_NAME)?;
    let tagline = text(object, "tagline", MAX_TAGLINE)?;
    let description = text(object, "description", MAX_DESCRIPTION)?;
    let repo = text(object, "repo", 201)?;
    if !valid_repo(&repo) {
        return Err(format!("invalid GitHub repository {repo:?}"));
    }
    let color = object
        .get("color")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "color must be a #RRGGBB string".to_owned())?;
    let color = parse_color(color)?;
    let community = match object.get("community") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| "community must be a boolean".to_owned())?,
    };
    Ok(CatalogApp {
        id,
        name,
        technical_name,
        repo,
        tagline,
        description,
        color,
        community,
    })
}

fn text(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    max: usize,
) -> Result<String, String> {
    let value = object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("{key} must be a string"))?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{key} must not be empty"));
    }
    if trimmed.chars().count() > max {
        return Err(format!("{key} exceeds {max} characters"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{key} contains control characters"));
    }
    Ok(trimmed.to_owned())
}

fn valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    !owner.is_empty()
        && !name.is_empty()
        && !name.contains('/')
        && owner != "."
        && owner != ".."
        && name != "."
        && name != ".."
        && owner.len() <= 100
        && name.len() <= 100
        && owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn parse_color(value: &str) -> Result<[u8; 3], String> {
    let hex = value
        .strip_prefix('#')
        .ok_or_else(|| format!("invalid color {value:?}"))?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("invalid color {value:?}"));
    }
    let channel = |range: std::ops::Range<usize>| {
        u8::from_str_radix(&hex[range], 16).expect("validated hex digits")
    };
    Ok([channel(0..2), channel(2..4), channel(4..6)])
}

pub fn load_cache(dir: &Path) -> Option<Vec<CatalogApp>> {
    let path = cache_path(dir);
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() as usize > MAX_CATALOG_BYTES {
        log::warn!(target: "catalog", "catalog_cache_rejected reason=size_or_type");
        return None;
    }
    match fs::read(&path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| parse(&bytes))
    {
        Ok(apps) => Some(apps),
        Err(error) => {
            log::warn!(target: "catalog", "catalog_cache_invalid error={error}");
            None
        }
    }
}

pub fn save_cache(dir: &Path, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(format!("Catalog exceeds {MAX_CATALOG_BYTES} bytes"));
    }
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = cache_path(dir);
    let temporary = dir.join("catalog.json.tmp");
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temporary, &path).map_err(|error| error.to_string())
}

pub fn fetch() -> Result<(Vec<CatalogApp>, Vec<u8>), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(concat!("Xinghe-Launcher/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(url())
        .send()
        .map_err(|error| format!("Could not fetch catalog: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Catalog request failed with HTTP {}",
            response.status()
        ));
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_CATALOG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read catalog: {error}"))?;
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(format!("Catalog exceeds {MAX_CATALOG_BYTES} bytes"));
    }
    let apps = parse(&bytes)?;
    Ok((apps, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": "Example App",
            "technical_name": "example-app",
            "repo": "owner/example-app",
            "tagline": "A real app",
            "description": "A real application entry.",
            "color": "#3388FF",
            "community": false
        })
    }

    fn catalog(apps: &[serde_json::Value]) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"schema": 1, "apps": apps})).unwrap()
    }

    #[test]
    fn parses_a_valid_catalog() {
        let apps = parse(&catalog(&[entry("example")])).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "example");
        assert_eq!(apps[0].repo, "owner/example-app");
        assert_eq!(apps[0].color, [0x33, 0x88, 0xFF]);
        assert!(!apps[0].community);
    }

    #[test]
    fn empty_catalog_is_valid() {
        assert!(parse(&catalog(&[])).unwrap().is_empty());
    }

    #[test]
    fn rejects_invalid_documents() {
        let cases = [
            (
                br#"{"schema":2,"apps":[]}"#.to_vec(),
                "schema",
            ),
            (
                br#"{"schema":1,"apps":{}}"#.to_vec(),
                "apps",
            ),
            (
                serde_json::to_vec(&serde_json::json!({"schema":1,"apps":[entry("Upper")]})).unwrap(),
                "id",
            ),
            (
                serde_json::to_vec(
                    &serde_json::json!({"schema":1,"apps":[entry("same"), entry("same")]}),
                )
                .unwrap(),
                "Duplicate",
            ),
            (
                serde_json::to_vec(&serde_json::json!({"schema":1,"apps":[{
                    "id":"x","name":"X","technical_name":"X","repo":"owner","tagline":"t","description":"d","color":"#000000"
                }]})).unwrap(),
                "repository",
            ),
            (
                serde_json::to_vec(&serde_json::json!({"schema":1,"apps":[{
                    "id":"x","name":"X","technical_name":"X","repo":"owner/repo/extra","tagline":"t","description":"d","color":"#000000"
                }]})).unwrap(),
                "repository",
            ),
            (
                serde_json::to_vec(&serde_json::json!({"schema":1,"apps":[{
                    "id":"x","name":"X","technical_name":"X","repo":"owner/repo","tagline":"t","description":"d","color":"blue"
                }]})).unwrap(),
                "color",
            ),
            (
                serde_json::to_vec(&serde_json::json!({"schema":1,"apps":[{
                    "id":"x","name":"X","technical_name":"X","repo":"owner/repo","tagline":"t","description":"d","color":"#000000","community":"no"
                }]})).unwrap(),
                "community",
            ),
        ];
        for (bytes, expected) in cases {
            let error = parse(&bytes).unwrap_err();
            assert!(
                error.to_lowercase().contains(&expected.to_lowercase()),
                "{error} did not mention {expected}"
            );
        }
    }

    #[test]
    fn rejects_catalogs_over_the_limits() {
        let too_many: Vec<_> = (0..MAX_APPS + 1)
            .map(|index| entry(&format!("app-{index}")))
            .collect();
        assert!(
            parse(&catalog(&too_many))
                .unwrap_err()
                .contains("more than")
        );

        let oversized = vec![b' '; MAX_CATALOG_BYTES + 1];
        assert!(parse(&oversized).unwrap_err().contains("exceeds"));
    }

    #[test]
    fn cache_round_trips_and_rejects_invalid_documents() {
        let temp = tempfile::tempdir().unwrap();
        let bytes = catalog(&[entry("example")]);
        save_cache(temp.path(), &bytes).unwrap();
        assert!(cache_path(temp.path()).is_file());
        assert!(!temp.path().join("catalog.json.tmp").exists());
        assert_eq!(load_cache(temp.path()).unwrap().len(), 1);

        fs::write(cache_path(temp.path()), b"not json").unwrap();
        assert!(load_cache(temp.path()).is_none());
        fs::remove_file(cache_path(temp.path())).unwrap();
        assert!(load_cache(temp.path()).is_none());
    }

    #[test]
    fn the_repository_catalog_is_valid() {
        let apps = parse(include_str!("../../catalog.json").as_bytes()).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "cutcraft");
        assert_eq!(apps[0].repo, "nguyennhat2002/CutCraft");
        assert_eq!(apps[0].technical_name, "CutCraft");
        assert!(!apps[0].community);
    }

    #[test]
    fn catalog_url_is_pinned_to_the_launcher_repository() {
        let url = url();
        assert!(url.starts_with("https://raw.githubusercontent.com/"));
        assert!(url.contains(model::DEFAULT_SELF_UPDATE_REPO));
        assert!(url.ends_with("/main/catalog.json"));
    }
}
