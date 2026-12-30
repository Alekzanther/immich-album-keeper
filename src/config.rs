//! Reads the server, API key and folders from Immich Folder Watch's own config,
//! so there is one place to change them.
use anyhow::{Context, Result, bail};
use std::{collections::HashSet, fs, path::{Path, PathBuf}};
use yaml_rust2::YamlLoader;

pub struct Config {
    pub url: String,
    pub key: String,
    pub sources: Vec<Source>,
}

pub struct Source {
    pub root: PathBuf,
    /// Lower-case, without the dot. Empty means every file.
    pub extensions: HashSet<String>,
}

pub fn load(path: &Path) -> Result<Config> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("cannot read the Immich Folder Watch config {}", path.display()))?;
    let docs = YamlLoader::load_from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("{} is not valid YAML", path.display()))?;
    let Some(doc) = docs.first() else { bail!("{} is empty", path.display()) };

    let url = doc["immich"]["serverApiUrl"].as_str().unwrap_or("").trim_end_matches('/').to_string();
    let key = doc["immich"]["apiKey"].as_str().unwrap_or("").to_string();
    let mut sources = Vec::new();
    for s in doc["watch"]["sources"].as_vec().into_iter().flatten() {
        let Some(root) = s["path"].as_str().filter(|p| !p.is_empty()) else { continue };
        // Two-way mode makes albums itself and can delete originals: two programs must not both do it.
        if s["syncMode"].as_str().is_some_and(|m| m.eq_ignore_ascii_case("sync")) {
            bail!("Folder Watch has {root} in two-way mode. Change its Sync Mode to \"Upload everything in the folder\"");
        }
        let extensions = s["extensions"].as_vec().into_iter().flatten().filter_map(|e| e.as_str());
        sources.push(Source {
            root: PathBuf::from(root),
            extensions: extensions.map(|e| e.trim_start_matches('.').to_lowercase()).collect(),
        });
    }
    if url.is_empty() || key.is_empty() || sources.is_empty() {
        bail!("no server address, API key or folder in {}", path.display());
    }
    Ok(Config { url, key, sources })
}
