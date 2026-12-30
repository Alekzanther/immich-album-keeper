#![allow(dead_code)]
use serde_json::{Value, json};
use std::{collections::{BTreeMap, BTreeSet}, sync::{Arc, Mutex}, thread};
use tiny_http::{Header, Response, Server};

#[derive(Default)]
pub struct Data {
    pub uploaded: BTreeSet<String>,
    pub albums: BTreeMap<String, (String, BTreeSet<String>)>,
    pub next: usize,
    pub refuse: Vec<&'static str>,
    pub writes: usize,
    /// Requests for one photo.
    pub gets: usize,
    /// Asset ids that a search does not return.
    pub unlisted: BTreeSet<String>,
    /// Asset id -> what was set on it.
    pub photos: BTreeMap<String, Value>,
}

pub struct Mock {
    pub url: String,
    pub data: Arc<Mutex<Data>>,
}

fn photo(d: &Data, id: &str) -> Value {
    let set = d.photos.get(id).cloned().unwrap_or(json!({ "dateTimeOriginal": "2013-04-07T14:00:00.000+00:00" }));
    let date = set["dateTimeOriginal"].as_str().map(|s| format!("{}Z", &s[..23]));
    json!({ "id": id, "localDateTime": date.clone().unwrap_or("2026-01-01T00:00:00.000Z".into()), "exifInfo": {
        "dateTimeOriginal": date, "latitude": set["latitude"], "longitude": set["longitude"],
        "description": set["description"].as_str().unwrap_or("") } })
}

/// An asset's id is its checksum with "asset-" in front.
fn handle(d: &mut Data, method: &str, url: &str, body: Value) -> (u16, Value) {
    let path = url.split('?').next().unwrap();
    let parts: Vec<_> = path.strip_prefix("/api").unwrap_or(path).trim_matches('/').split('/').collect();
    if d.refuse.contains(&method) {
        return (403, json!({ "message": "Missing required permission" }));
    }
    let ids = |b: &Value| -> Vec<String> { b["ids"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().into()).collect() };
    match (method, parts.as_slice()) {
        ("GET", ["dump"]) => (200, json!(d.albums.values().map(|(n, a)| (n.clone(), a.len())).collect::<BTreeMap<_, _>>())),
        ("POST", ["upload"]) => {
            d.uploaded.insert(body["checksum"].as_str().unwrap().into());
            (200, json!({}))
        }
        ("GET", ["api-keys", "me"]) => (200, json!({ "permissions": ["all"] })),
        ("GET", ["assets", id]) => {
            d.gets += 1;
            (200, photo(d, id))
        }
        ("POST", ["search", "metadata"]) => {
            // Small pages, so that tests need several.
            let (page, size) = (body["page"].as_u64().unwrap() as usize, 20);
            let all: Vec<_> = d.uploaded.iter().map(|s| format!("asset-{s}")).filter(|id| !d.unlisted.contains(id)).collect();
            let items: Vec<_> = all.iter().skip((page - 1) * size).take(size).map(|id| photo(d, id)).collect();
            let next = (all.len() > page * size).then(|| (page + 1).to_string());
            (200, json!({ "assets": { "items": items, "nextPage": next } }))
        }
        ("PUT", ["assets", id]) => {
            d.writes += 1;
            let p = d.photos.entry(id.to_string()).or_insert(json!({ "dateTimeOriginal": "2013-04-07T14:00:00.000+00:00" }));
            for (k, v) in body.as_object().unwrap() {
                p[k] = v.clone();
            }
            (200, json!({}))
        }
        ("GET", ["albums"]) => (200, json!(d.albums.iter().map(|(id, (n, _))| json!({ "id": id, "albumName": n })).collect::<Vec<_>>())),
        ("POST", ["albums"]) => {
            d.next += 1;
            d.writes += 1;
            let (id, name) = (format!("album-{}", d.next), body["albumName"].as_str().unwrap().to_string());
            d.albums.insert(id.clone(), (name.clone(), BTreeSet::new()));
            (201, json!({ "id": id, "albumName": name }))
        }
        ("PATCH", ["albums", id]) => {
            d.writes += 1;
            d.albums.get_mut(*id).unwrap().0 = body["albumName"].as_str().unwrap().into();
            (200, json!({}))
        }
        ("POST", ["assets", "bulk-upload-check"]) => {
            let results: Vec<_> = body["assets"].as_array().unwrap().iter().map(|a| {
                let sum = a["checksum"].as_str().unwrap();
                if d.uploaded.contains(sum) { json!({ "id": a["id"], "action": "reject", "assetId": format!("asset-{sum}"), "isTrashed": false }) }
                else { json!({ "id": a["id"], "action": "accept" }) }
            }).collect();
            (200, json!({ "results": results }))
        }
        ("PUT", ["albums", id, "assets"]) => {
            d.writes += 1;
            let set = &mut d.albums.get_mut(*id).unwrap().1;
            (200, json!(ids(&body).into_iter().map(|a| if set.insert(a.clone()) { json!({ "id": a, "success": true }) } else { json!({ "id": a, "success": false, "error": "duplicate" }) }).collect::<Vec<_>>()))
        }
        ("DELETE", ["albums", id, "assets"]) => {
            d.writes += 1;
            let set = &mut d.albums.get_mut(*id).unwrap().1;
            (200, json!(ids(&body).into_iter().map(|a| if set.remove(&a) { json!({ "id": a, "success": true }) } else { json!({ "id": a, "success": false, "error": "not_found" }) }).collect::<Vec<_>>()))
        }
        _ => (404, json!({ "message": format!("{method} {url}") })),
    }
}

impl Mock {
    pub fn start(addr: &str) -> Self {
        let server = Server::http(addr).unwrap();
        let url = format!("http://{}/api", server.server_addr());
        let data = Arc::new(Mutex::new(Data::default()));
        let shared = data.clone();
        thread::spawn(move || {
            for mut r in server.incoming_requests() {
                let mut text = String::new();
                let _ = r.as_reader().read_to_string(&mut text);
                let body = serde_json::from_str(&text).unwrap_or(Value::Null);
                let (status, answer) = handle(&mut shared.lock().unwrap(), &r.method().to_string(), r.url(), body);
                let json = Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap();
                let _ = r.respond(Response::from_string(answer.to_string()).with_status_code(status).with_header(json));
            }
        });
        Self { url, data }
    }
}
