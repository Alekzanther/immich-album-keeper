//! Optional: dates, places and descriptions for the photos of a folder, from photo-details.json.
//! Meant for scans, which carry the day they were scanned. Only Immich is changed, not the files.
use crate::{immich::{Immich, Photo}, keeper::{Scan, Stop, rank}, store::{Given, State, Store}};
use anyhow::{Context, Result, bail};
use jiff::{civil::DateTime, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
    time::{Duration, Instant},
};
use unicode_normalization::UnicodeNormalization;

pub const FILE: &str = "photo-details.json";

/// Album name, or just the folder's own name -> what to fill in.
pub type Details = BTreeMap<String, Detail>;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Detail {
    /// "1974-10-16". Given to photos whose own date is outside `keep`.
    #[serde(default)]
    pub date: Option<String>,
    /// First and last day that are believable for a photo in this folder.
    #[serde(default)]
    pub keep: Option<(String, String)>,
    /// Latitude and longitude, for photos without a place.
    #[serde(default)]
    pub place: Option<(f64, f64)>,
    /// The time zone there, "Europe/Stockholm". Needed with `place`: once a photo has a place, Immich
    /// shows its time as it was there, which would be hours off from what the camera's clock said.
    #[serde(default)]
    pub zone: Option<String>,
    /// For photos without a description.
    #[serde(default)]
    pub description: Option<String>,
}

/// None if there is no such file.
pub fn load(path: &Path) -> Result<Option<Details>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let raw: Details = serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(|| format!("mistake in {}", path.display()))?;
    for (name, d) in &raw {
        let days = d.date.iter().chain(d.keep.iter().flat_map(|(a, b)| [a, b]));
        if let Some(bad) = days.into_iter().find(|s| !is_day(s)) {
            bail!("\"{name}\" in {}: \"{bad}\" is not a date like 1974-10-16", path.display());
        }
        if d.place.is_some_and(|(lat, lon)| !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon)) {
            bail!("\"{name}\" in {}: the place is not a latitude and longitude", path.display());
        }
    }
    for (name, d) in &raw {
        match &d.zone {
            Some(z) if TimeZone::get(z).is_err() => bail!("\"{name}\" in {}: \"{z}\" is not a time zone like Europe/Stockholm", path.display()),
            None if d.place.is_some() => bail!("\"{name}\" in {}: a place needs a \"zone\" like Europe/Stockholm", path.display()),
            _ => {}
        }
    }
    Ok(Some(raw.into_iter().map(|(name, d)| (name.nfc().collect(), d)).collect()))
}

/// "1974-10-16T12:00:00" on the clocks of that zone -> "1974-10-16T12:00:00.000+01:00".
fn with_offset(local: &str, zone: Option<&str>) -> Result<String> {
    let Some(zone) = zone else { return Ok(format!("{local}.000+00:00")) };
    let at = TimeZone::get(zone)?.to_zoned_datetime(local.parse::<DateTime>()?)?;
    Ok(at.strftime("%Y-%m-%dT%H:%M:%S.000%:z").to_string())
}

fn is_day(s: &str) -> bool {
    let p: Vec<_> = s.split('-').collect();
    let n = |i: usize| p[i].parse::<u32>().unwrap_or(0);
    s.is_ascii() && s.len() == 10 && p.len() == 3 && p[0].len() == 4 && n(0) > 1800 && (1..=12).contains(&n(1)) && (1..=31).contains(&n(2))
}

/// "IMG_9" before "IMG_10".
fn natural(name: &str) -> Vec<(u64, String)> {
    let mut out: Vec<(u64, String)> = vec![(0, String::new())];
    for c in name.to_lowercase().chars() {
        let last = out.last_mut().expect("never empty");
        match c.to_digit(10) {
            Some(d) if last.1.is_empty() => last.0 = last.0.saturating_mul(10).saturating_add(d.into()),
            Some(d) => out.push((d.into(), String::new())),
            None => last.1.push(c),
        }
    }
    out
}

struct Target<'a> {
    sha1: &'a str,
    detail: &'a Detail,
    /// Local time to use if the date is replaced: noon and onwards, in file name order.
    time: Option<String>,
    /// Changes when the entry in the file does.
    entry: String,
}

type Folders<'a> = BTreeMap<(usize, &'a str), Vec<(Vec<(u64, String)>, &'a str)>>;

fn targets<'a>(scan: &'a Scan, state: &'a State, details: &'a Details) -> Vec<Target<'a>> {
    let mut folders: Folders = BTreeMap::new();
    for f in &scan.files {
        if let (Some(row), true) = (state.files.get(&f.key()), scan.names.contains_key(&f.folder)) {
            folders.entry(rank(&f.folder)).or_default().push((natural(&f.name()), &row.sha1));
        }
    }
    let mut seen: HashMap<&str, ()> = HashMap::new();
    let mut out = Vec::new();
    for ((_, folder), mut photos) in folders {
        let own: String = Path::new(folder).file_name().unwrap_or_default().to_string_lossy().nfc().collect();
        let Some(detail) = details.get(&scan.names[folder]).or_else(|| details.get(&own)) else { continue };
        let entry: String =
            Sha1::digest(serde_json::to_vec(detail).unwrap_or_default()).iter().take(8).map(|b| format!("{b:02x}")).collect();
        photos.sort();
        let step = (36_000 / photos.len()).clamp(1, 60);
        for (i, (_, sha1)) in photos.iter().enumerate() {
            // A photo that is also in another folder belongs to the one nearest the top.
            if seen.insert(sha1, ()).is_some() {
                continue;
            }
            let s = (i * step).min(36_000);
            let time = detail.date.as_ref().map(|d| format!("{d}T{:02}:{:02}:{:02}", 12 + s / 3600, s / 60 % 60, s % 60));
            out.push(Target { sha1, detail, time, entry: entry.clone() });
        }
    }
    out
}

/// Fills in what is missing or impossible. Each photo is handled once, unless its entry changes,
/// so whatever someone changes in Immich afterwards stays.
pub fn apply(immich: &Immich, scan: &Scan, state: &mut State, store: &Store, details: &Details, stop: &Stop) -> Result<()> {
    let snapshot = std::mem::take(&mut state.files);
    let holder = State { files: snapshot, ..State::default() };
    let all = targets(scan, &holder, details);
    let result = fill_in(immich, state, &holder, store, &all, stop);
    drop(all);
    state.files = holder.files;
    result
}

fn fill_in(immich: &Immich, state: &mut State, holder: &State, store: &Store, all: &[Target], stop: &Stop) -> Result<()> {
    let todo: Vec<_> = all.iter().filter(|t| state.given.get(t.sha1).is_none_or(|g| g.entry != t.entry)).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let assets = immich.find(&todo.iter().map(|t| t.sha1.to_string()).collect::<Vec<_>>())?;
    if assets.len() > 100 {
        store.log(&format!("checking dates and places of {} photos", assets.len()));
    }
    let mut photos = immich.photos(&assets.values().map(String::as_str).collect::<HashSet<_>>())?;
    let (mut dates, mut places, mut texts, mut errors) = (0, 0, 0, 0);
    let mut last_save = Instant::now();
    for t in todo {
        let Some(now) = assets.get(t.sha1).and_then(|id| photos.remove(id)) else { continue };
        if stop.is_set() {
            break;
        }
        let before = state.given.get(t.sha1).cloned().unwrap_or_default();
        match one(immich, now, t, before) {
            Ok(None) => {} // Immich has not read this photo yet; next time.
            Ok(Some((given, changed))) => {
                dates += usize::from(changed[0]);
                places += usize::from(changed[1]);
                texts += usize::from(changed[2]);
                errors = 0;
                state.given.insert(t.sha1.into(), given);
            }
            Err(e) => {
                errors += 1;
                store.warn(&format!("cannot fill in details: {e:#}"));
                if errors == 5 {
                    break;
                }
            }
        }
        if last_save.elapsed() > Duration::from_secs(60) {
            store.save_with_files(state, holder)?;
            last_save = Instant::now();
        }
    }
    if dates + places + texts > 0 {
        store.log(&format!("filled in {dates} dates, {places} places and {texts} descriptions"));
    }
    Ok(())
}

fn one(immich: &Immich, now: Photo, t: &Target, before: Given) -> Result<Option<(Given, [bool; 3])>> {
    let Some(exif) = now.exif_info.filter(|e| e.date_time_original.is_some()) else { return Ok(None) };
    let mut given = Given { entry: t.entry.clone(), ..before };
    let mut change = Map::new();

    let zone = t.detail.zone.as_deref();
    let shown: String = now.local_date_time.chars().take(19).collect();
    if let Some(time) = &t.time {
        let day = &shown[..shown.len().min(10)];
        // Years above 9999 are written "+12024-..." and would sort first; they are never believable.
        let believable = !shown.starts_with(['+', '-']) && t.detail.keep.as_ref().is_some_and(|(a, b)| a.as_str() <= day && day <= b.as_str());
        let ours = given.date.as_ref().is_none_or(|d| *d == shown);
        if !believable && ours && shown != *time {
            change.insert("dateTimeOriginal".into(), json!(with_offset(time, zone)?));
            given.was.get_or_insert(shown.clone());
            given.date = Some(time.clone());
        }
    }
    let redated = change.contains_key("dateTimeOriginal");
    if let Some((lat, lon)) = t.detail.place {
        let close = |a: f64, b: f64| (a - b).abs() < 0.0001;
        let free = match (exif.latitude, exif.longitude) {
            (Some(a), Some(b)) => given.place.is_some_and(|p| close(a, p.0) && close(b, p.1)) && !(close(a, lat) && close(b, lon)),
            _ => given.place.is_none(),
        };
        if free {
            change.insert("latitude".into(), json!(lat));
            change.insert("longitude".into(), json!(lon));
            given.place = Some((lat, lon));
            // Keep the clock time the photo has now.
            if !redated {
                change.insert("dateTimeOriginal".into(), json!(with_offset(&shown, zone)?));
            }
        }
    }
    if let Some(text) = &t.detail.description {
        let current = exif.description.unwrap_or_default();
        if current != *text && current == given.description.clone().unwrap_or_default() {
            change.insert("description".into(), json!(text));
            given.description = Some(text.clone());
        }
    }
    let changed = [redated, change.contains_key("latitude"), change.contains_key("description")];
    if !change.is_empty() {
        immich.update_photo(&now.id, change.into())?;
    }
    Ok(Some((given, changed)))
}
