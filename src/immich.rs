//! The few Immich API calls we need. None of them can delete a photo or an album.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::{HashMap, HashSet}, time::Duration};
use ureq::{Agent, Body, http::Response};

/// Items per request.
const BATCH: usize = 500;
/// The most that a search returns at once.
const PAGE: usize = 1000;
/// Up to this many photos are asked for one by one. Firewalls such as CrowdSec take a quick run of
/// GET requests to different addresses for a crawler (from 40) and block the whole household.
pub const SINGLE: usize = 25;

pub const PERMISSIONS: [&str; 6] = [
    "asset.upload", "album.read", "album.create", "album.update", "albumAsset.create", "albumAsset.delete",
];

/// Also needed to fill in dates, places and descriptions.
pub const DETAIL_PERMISSIONS: [&str; 2] = ["asset.read", "asset.update"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Photo {
    pub id: String,
    pub local_date_time: String,
    pub exif_info: Option<Exif>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Exif {
    pub date_time_original: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub description: Option<String>,
}

pub struct Immich {
    agent: Agent,
    url: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Album {
    pub id: String,
    pub album_name: String,
}

#[derive(Deserialize)]
struct Checks {
    results: Vec<Check>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    id: String,
    asset_id: Option<String>,
    is_trashed: Option<bool>,
}

#[derive(Deserialize)]
struct BulkResult {
    id: String,
    success: bool,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Search {
    assets: Found,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    items: Vec<Photo>,
    next_page: Option<String>,
}

#[derive(Deserialize)]
struct ApiKey {
    permissions: Vec<String>,
}

impl Immich {
    pub fn new(url: &str, key: &str) -> Self {
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        Self { agent, url: url.into(), key: key.into() }
    }

    fn send<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<Value>) -> Result<T> {
        let url = format!("{}{path}", self.url);
        let bytes = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let get = |r: ureq::RequestBuilder<ureq::typestate::WithoutBody>| {
            r.header("x-api-key", &self.key).header("accept", "application/json")
        };
        let put = |r: ureq::RequestBuilder<ureq::typestate::WithBody>| {
            r.header("x-api-key", &self.key)
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .send(&bytes[..])
        };
        let sent = match method {
            "GET" => get(self.agent.get(&url)).call(),
            "DELETE" => put(self.agent.delete(&url).force_send_body()),
            "POST" => put(self.agent.post(&url)),
            "PUT" => put(self.agent.put(&url)),
            "PATCH" => put(self.agent.patch(&url)),
            _ => unreachable!("unsupported method"),
        };
        let mut response: Response<Body> = sent.with_context(|| format!("cannot reach Immich ({method} {path})"))?;
        let status = response.status();
        let text = response.body_mut().with_config().limit(64 << 20).read_to_string()?;
        if !status.is_success() {
            let detail: String = text.chars().take(200).collect();
            bail!("Immich answered {status} to {method} {path}: {detail}");
        }
        serde_json::from_str(&text).with_context(|| format!("unexpected answer from Immich to {method} {path}"))
    }

    pub fn key_permissions(&self) -> Result<Vec<String>> {
        Ok(self.send::<ApiKey>("GET", "/api-keys/me", None)?.permissions)
    }

    /// Details by asset id. Some can be missing: they come next time.
    pub fn photos(&self, ids: &HashSet<&str>) -> Result<HashMap<String, Photo>> {
        let mut out: HashMap<String, Photo> = HashMap::new();
        if ids.len() > SINGLE {
            let mut page = Some(1);
            while let Some(n) = page {
                let found: Search =
                    self.send("POST", "/search/metadata", Some(json!({ "page": n, "size": PAGE, "withExif": true })))?;
                out.extend(found.assets.items.into_iter().filter(|p| ids.contains(p.id.as_str())).map(|p| (p.id.clone(), p)));
                page = found.assets.next_page.and_then(|p| p.parse().ok()).filter(|p| *p > n && out.len() < ids.len());
            }
        }
        let missing: Vec<_> = ids.iter().filter(|id| !out.contains_key(**id)).take(SINGLE).collect();
        for id in missing {
            out.insert(id.to_string(), self.send("GET", &format!("/assets/{id}"), None)?);
        }
        Ok(out)
    }

    pub fn update_photo(&self, id: &str, change: Value) -> Result<()> {
        self.send::<Value>("PUT", &format!("/assets/{id}"), Some(change))?;
        Ok(())
    }

    pub fn albums(&self) -> Result<Vec<Album>> {
        self.send("GET", "/albums?isOwned=true", None)
    }

    pub fn create_album(&self, name: &str) -> Result<String> {
        Ok(self.send::<Album>("POST", "/albums", Some(json!({ "albumName": name })))?.id)
    }

    pub fn rename_album(&self, id: &str, name: &str) -> Result<()> {
        self.send::<Value>("PATCH", &format!("/albums/{id}"), Some(json!({ "albumName": name })))?;
        Ok(())
    }

    /// Which of these SHA-1 checksums are in the library (and not in the trash)? Checksum -> asset id.
    pub fn find(&self, checksums: &[String]) -> Result<HashMap<String, String>> {
        let mut found = HashMap::new();
        for part in checksums.chunks(BATCH) {
            let assets: Vec<_> = part.iter().map(|c| json!({ "id": c, "checksum": c })).collect();
            let checks: Checks = self.send("POST", "/assets/bulk-upload-check", Some(json!({ "assets": assets })))?;
            for c in checks.results {
                if let (Some(asset), false) = (c.asset_id, c.is_trashed.unwrap_or(false)) {
                    found.insert(c.id, asset);
                }
            }
        }
        Ok(found)
    }

    /// Returns the asset ids that are in the album afterwards.
    pub fn add(&self, album: &str, assets: &[String]) -> Result<Vec<String>> {
        self.bulk("PUT", album, assets, "duplicate")
    }

    /// Returns the asset ids that are not in the album afterwards. The photos stay in the library.
    pub fn remove(&self, album: &str, assets: &[String]) -> Result<Vec<String>> {
        self.bulk("DELETE", album, assets, "not_found")
    }

    fn bulk(&self, method: &str, album: &str, assets: &[String], already: &str) -> Result<Vec<String>> {
        let mut done = Vec::new();
        for part in assets.chunks(BATCH) {
            let results: Vec<BulkResult> =
                self.send(method, &format!("/albums/{album}/assets"), Some(json!({ "ids": part })))?;
            done.extend(results.into_iter().filter(|r| r.success || r.error.as_deref() == Some(already)).map(|r| r.id));
        }
        Ok(done)
    }
}
