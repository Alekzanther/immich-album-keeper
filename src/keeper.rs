//! One pass: look at the folders, look at Immich, make the albums match.
use crate::{config::{self, Config, Source}, details, immich::Immich, store::{AlbumRow, FileRow, State, Store}};
use anyhow::{Context, Result, bail};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant, UNIX_EPOCH},
};
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;

/// Lets the service be stopped in the middle of a long pass.
#[derive(Clone, Default)]
pub struct Stop(Arc<(Mutex<bool>, Condvar)>);

impl Stop {
    pub fn set(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
    pub fn is_set(&self) -> bool {
        *self.0.0.lock().unwrap()
    }
    /// Returns true if asked to stop before the time is up.
    pub fn wait(&self, time: Duration) -> bool {
        let guard = self.0.0.lock().unwrap();
        *self.0.1.wait_timeout_while(guard, time, |stop| !*stop).unwrap().0
    }
}

pub struct Found {
    path: PathBuf,
    pub folder: String,
    size: u64,
    mtime: u64,
    /// OneDrive "online only": reading it would mean downloading it.
    cloud_only: bool,
}

impl Found {
    /// Enough to recognise a copied file without reading it.
    fn look(&self) -> (String, u64) {
        (self.name().to_lowercase(), self.size)
    }
    pub fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }
    /// Its key in the saved state.
    pub fn key(&self) -> String {
        text(&self.path)
    }
}

pub struct Scan {
    pub files: Vec<Found>,
    /// Folder path -> album name. Files directly in a watched folder have no album.
    pub names: BTreeMap<String, String>,
    /// How many folders are copies that share the album of the original.
    pub copies: usize,
    /// False if something could not be listed. Then nothing may be treated as moved or gone.
    pub complete: bool,
}

impl Scan {
    /// Files directly in a watched folder.
    pub fn without_album(&self) -> usize {
        self.files.iter().filter(|f| !self.names.contains_key(&f.folder)).count()
    }
}

pub fn scan(sources: &[Source], store: Option<&Store>) -> Result<Scan> {
    let mut out = Scan { files: Vec::new(), names: BTreeMap::new(), copies: 0, complete: true };
    let mut seen = HashSet::new();
    for source in sources {
        // A missing root is an unplugged disk, not a deleted collection.
        fs::read_dir(&source.root).with_context(|| format!("cannot open the photo folder {}", source.root.display()))?;
        for entry in WalkDir::new(&source.root).into_iter().filter_entry(|e| e.depth() == 0 || !is_hidden_folder(e)) {
            let listed = entry.map_err(anyhow::Error::from).and_then(|e| {
                let keep = e.file_type().is_file() && wanted(e.path(), source);
                Ok(if keep { Some((fs::symlink_metadata(e.path())?, e.into_path())) } else { None })
            });
            let (meta, path) = match listed {
                Ok(Some(f)) => f,
                Ok(None) => continue,
                Err(e) => {
                    out.complete = false;
                    if let Some(s) = store {
                        s.warn(&format!("cannot list part of the folder: {e}"));
                    }
                    continue;
                }
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            let dir = path.parent().unwrap_or(&source.root);
            let folder = text(dir);
            let parts: Vec<_> = dir.strip_prefix(&source.root)?.iter().map(|p| p.to_string_lossy()).collect();
            if !parts.is_empty() {
                out.names.entry(folder.clone()).or_insert_with(|| parts.join(" / ").nfc().collect());
            }
            let mtime = meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
            out.files.push(Found { path, folder, size: meta.len(), mtime, cloud_only: is_cloud_only(&meta) });
        }
    }
    share_with_copies(&mut out);
    Ok(out)
}

/// "Backup/Oslo trip" next to "Oslo trip" is a copy, not another event: it gets the same album name.
/// A copy has the same folder name, and more than half of the smaller one's files are in the other,
/// so it stays a copy when a few photos are later added or deleted on one side.
/// The folder nearest the top is the original.
fn share_with_copies(scan: &mut Scan) {
    let mut contents: BTreeMap<&str, HashSet<(String, u64)>> = BTreeMap::new();
    for f in scan.files.iter().filter(|f| scan.names.contains_key(&f.folder)) {
        contents.entry(&f.folder).or_default().insert(f.look());
    }
    let mut folders: Vec<_> = contents.keys().copied().collect();
    folders.sort_by_key(|f| rank(f));
    let mut originals: HashMap<String, Vec<&str>> = HashMap::new(); // by folder name
    for folder in folders {
        let last: String = Path::new(folder).file_name().unwrap_or_default().to_string_lossy().to_lowercase().nfc().collect();
        let here = &contents[folder];
        let same_name = originals.entry(last).or_default();
        let original = same_name.iter().find(|o| {
            let there = &contents[**o];
            here.intersection(there).count() * 2 > here.len().min(there.len())
        });
        match original {
            Some(o) => {
                let name = scan.names[*o].clone();
                scan.names.insert(folder.into(), name);
                scan.copies += 1;
            }
            None => same_name.push(folder),
        }
    }
}

/// Lowest is nearest the top.
pub fn rank(folder: &str) -> (usize, &str) {
    (Path::new(folder).components().count(), folder)
}

/// Album name -> number of photos, for showing before anything is created.
pub fn preview(scan: &Scan) -> BTreeMap<&str, usize> {
    let mut photos: BTreeMap<&str, HashSet<(String, u64)>> = BTreeMap::new();
    for f in &scan.files {
        if let Some(name) = scan.names.get(&f.folder) {
            photos.entry(name).or_default().insert(f.look());
        }
    }
    photos.into_iter().map(|(name, p)| (name, p.len())).collect()
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Such as Picasa's ".picasaoriginals". Explorer does not show them, so nobody expects albums of them.
fn is_hidden_folder(e: &walkdir::DirEntry) -> bool {
    e.file_type().is_dir() && (e.file_name().to_string_lossy().starts_with('.') || has_hidden_attribute(e.path()))
}

#[cfg(windows)]
fn has_hidden_attribute(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & HIDDEN != 0)
}

#[cfg(not(windows))]
fn has_hidden_attribute(_: &Path) -> bool {
    false
}

fn wanted(path: &Path, source: &Source) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    source.extensions.is_empty() || source.extensions.contains(&ext)
}

#[cfg(windows)]
fn is_cloud_only(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    meta.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(windows))]
fn is_cloud_only(_: &fs::Metadata) -> bool {
    false
}

/// None if asked to stop.
fn checksum(path: &Path, stop: &Stop) -> Result<Option<String>> {
    let mut file = File::open(path)?;
    let mut hash = Sha1::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        if stop.is_set() {
            return Ok(None);
        }
        match file.read(&mut buf)? {
            0 => return Ok(Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())),
            n => hash.update(&buf[..n]),
        }
    }
}

pub struct Keeper {
    pub config_path: PathBuf,
    pub store: Store,
    pub state: State,
    last_summary: String,
}

impl Keeper {
    pub fn new(config_path: PathBuf, store: Store) -> Self {
        let state = store.load();
        Self { config_path, store, state, last_summary: String::new() }
    }

    /// Runs until stopped. A failed pass is logged and tried again next time.
    pub fn run(&mut self, interval: Duration, stop: &Stop) {
        self.store.log(&format!("started, version {}", env!("CARGO_PKG_VERSION")));
        while !stop.is_set() {
            // The config is read every time, so changes made in Folder Watch are followed.
            match config::load(&self.config_path).and_then(|c| self.pass(&c, stop)) {
                Ok(()) => {}
                Err(e) => self.store.warn(&format!("{e:#}. Will try again.")),
            }
            if stop.wait(interval) {
                break;
            }
        }
        self.store.log("stopped");
    }

    pub fn pass(&mut self, cfg: &Config, stop: &Stop) -> Result<()> {
        if self.state.server != cfg.url {
            // Another server: its albums have nothing to do with the ones we knew.
            self.state.albums.clear();
            self.state.placed.clear();
            self.state.given.clear();
            self.state.server = cfg.url.clone();
        }
        let scan = scan(&cfg.sources, Some(&self.store))?;
        let result = self.read_new_files(&scan, stop).and_then(|unread| {
            if stop.is_set() {
                return Ok(());
            }
            let immich = Immich::new(&cfg.url, &cfg.key);
            self.update_albums(&immich, &scan, &unread)?;
            match details::load(&self.store.path(details::FILE))? {
                Some(d) => details::apply(&immich, &scan, &mut self.state, &self.store, &d, stop),
                None => Ok(()),
            }
        });
        // Also after an error: albums created before it must be remembered.
        self.store.save(&self.state).context("cannot save state.json")?;
        result
    }

    /// Returns the folders that contain a file we could not read.
    fn read_new_files(&mut self, scan: &Scan, stop: &Stop) -> Result<HashSet<String>> {
        let mut unread = HashSet::new();
        let mut last_save = Instant::now();
        let is_new = |state: &State, f: &Found| {
            state.files.get(&text(&f.path)).is_none_or(|r| (r.size, r.mtime) != (f.size, f.mtime))
        };
        let new: Vec<_> = scan.files.iter().filter(|f| is_new(&self.state, f)).collect();
        if new.len() > 100 {
            self.store.log(&format!("reading {} new photos, this can take a while", new.len()));
        }
        for f in new {
            let key = text(&f.path);
            if f.cloud_only {
                self.store.warn(&format!("only in the cloud, not on this computer: {key}"));
                self.state.files.remove(&key);
                unread.insert(f.folder.clone());
                continue;
            }
            match checksum(&f.path, stop) {
                Ok(Some(sha1)) => {
                    self.state.files.insert(key, FileRow { size: f.size, mtime: f.mtime, sha1 });
                }
                Ok(None) => return Ok(unread),
                Err(e) => {
                    self.store.warn(&format!("cannot read {key}: {e}"));
                    self.state.files.remove(&key);
                    unread.insert(f.folder.clone());
                }
            }
            if last_save.elapsed() > Duration::from_secs(60) {
                self.store.save(&self.state)?;
                last_save = Instant::now();
            }
        }
        if scan.complete {
            let present: HashSet<_> = scan.files.iter().map(|f| text(&f.path)).collect();
            self.state.files.retain(|path, _| present.contains(path));
        }
        Ok(unread)
    }

    fn update_albums(&mut self, immich: &Immich, scan: &Scan, unread: &HashSet<String>) -> Result<()> {
        // What the disk says: folder -> checksums. Files directly in a root are only in `in_root`.
        let mut disk: BTreeMap<&str, BTreeSet<&str>> = scan.names.keys().map(|f| (f.as_str(), BTreeSet::new())).collect();
        let mut in_root: HashSet<&str> = HashSet::new();
        let files = std::mem::take(&mut self.state.files);
        for f in &scan.files {
            let Some(row) = files.get(&text(&f.path)) else { continue };
            match disk.get_mut(f.folder.as_str()) {
                Some(set) => { set.insert(&row.sha1); }
                None => { in_root.insert(&row.sha1); }
            }
        }
        let result = self.reconcile(immich, scan, unread, &disk, &in_root);
        drop(disk);
        drop(in_root);
        self.state.files = files;
        result
    }

    fn reconcile(
        &mut self,
        immich: &Immich,
        scan: &Scan,
        unread: &HashSet<String>,
        disk: &BTreeMap<&str, BTreeSet<&str>>,
        in_root: &HashSet<&str>,
    ) -> Result<()> {
        let mut current: HashMap<String, String> = HashMap::new(); // album id -> name in Immich
        let mut by_name: HashMap<String, String> = HashMap::new();
        for a in immich.albums()? {
            by_name.entry(a.album_name.nfc().collect()).or_insert_with(|| a.id.clone());
            current.insert(a.id, a.album_name);
        }

        if scan.complete {
            self.follow_renamed_folders(scan, disk, &by_name);
        }
        // An album shared with copies is named after the original only.
        let mut original: BTreeMap<&str, &str> = BTreeMap::new(); // album id -> folder
        for (folder, album) in &self.state.albums {
            let o = original.entry(&album.id).or_insert(folder);
            if rank(folder) < rank(o) {
                *o = folder;
            }
        }
        let renames: Vec<_> = original
            .into_iter()
            .filter_map(|(id, folder)| {
                let (had, wanted) = (&self.state.albums[folder].name, scan.names.get(folder)?);
                // Only rename albums that still have the name we gave them.
                (wanted != had && current.get(id) == Some(had)).then(|| (id.to_string(), had.clone(), wanted.clone()))
            })
            .collect();
        for (id, had, wanted) in renames {
            match immich.rename_album(&id, &wanted) {
                Ok(()) => {
                    self.store.log(&format!("renamed album \"{had}\" to \"{wanted}\""));
                    for a in self.state.albums.values_mut().filter(|a| a.id == id && a.name == had) {
                        a.name = wanted.clone();
                    }
                }
                Err(e) => self.store.warn(&format!("cannot rename album \"{had}\": {e:#}")),
            }
        }

        // Add what is new.
        let mut todo: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut deleted_albums = 0;
        for (&folder, shas) in disk {
            // An album deleted in Immich is not made again.
            if self.state.albums.get(folder).is_some_and(|a| !current.contains_key(&a.id)) {
                deleted_albums += 1;
                continue;
            }
            let placed = self.state.placed.get(folder);
            let new: Vec<_> = shas.iter().copied().filter(|s| placed.is_none_or(|p| !p.contains(*s))).collect();
            if !new.is_empty() {
                todo.insert(folder, new);
            }
        }
        let unique: BTreeSet<_> = todo.values().flatten().map(|s| s.to_string()).collect();
        let assets = immich.find(&unique.iter().cloned().collect::<Vec<_>>())?;
        for (&folder, shas) in &todo {
            let ids: HashMap<String, &str> = shas.iter().filter_map(|s| Some((assets.get(*s)?.clone(), *s))).collect();
            if ids.is_empty() {
                continue;
            }
            let name = &scan.names[folder];
            if !self.state.albums.contains_key(folder) {
                let id = match by_name.get(name) {
                    Some(id) => id.clone(),
                    None => {
                        let id = immich.create_album(name)?;
                        by_name.insert(name.clone(), id.clone());
                        current.insert(id.clone(), name.clone());
                        id
                    }
                };
                self.state.albums.insert(folder.into(), AlbumRow { id, name: name.clone() });
            }
            let album = &self.state.albums[folder];
            let done = immich.add(&album.id, &ids.keys().cloned().collect::<Vec<_>>())?;
            if done.len() < ids.len() {
                self.store.warn(&format!("Immich refused {} photos for \"{}\"", ids.len() - done.len(), album.name));
            }
            if !done.is_empty() {
                self.store.log(&format!("{}: added {}", album.name, done.len()));
            }
            let placed = self.state.placed.entry(folder.into()).or_default();
            placed.extend(done.iter().filter_map(|id| ids.get(id)).map(|s| s.to_string()));
        }

        if scan.complete {
            self.take_out_moved(immich, unread, disk, in_root, &current)?;
        }

        let total = disk.values().flatten().collect::<HashSet<_>>().len();
        let waiting = unique.iter().filter(|s| !assets.contains_key(*s)).count();
        let mut summary = format!("{total} photos in {} folders, {waiting} not uploaded to Immich yet", disk.len());
        if deleted_albums > 0 {
            summary += &format!(", {deleted_albums} folders skipped because their album was deleted in Immich");
        }
        if summary != self.last_summary {
            self.store.log(&summary);
            self.last_summary = summary;
        }
        if waiting == 0 && scan.complete && unread.is_empty() {
            self.store.clear_warnings();
        }
        Ok(())
    }

    /// A folder that is gone while a new one holds mostly the same photos was renamed or moved:
    /// keep its album instead of starting another.
    fn follow_renamed_folders(&mut self, scan: &Scan, disk: &BTreeMap<&str, BTreeSet<&str>>, by_name: &HashMap<String, String>) {
        let gone: Vec<String> = self.state.albums.keys().filter(|f| !disk.contains_key(f.as_str())).cloned().collect();
        for old in gone {
            let Some(had) = self.state.placed.get(&old).filter(|p| !p.is_empty()) else { continue };
            let best = disk
                .iter()
                .filter(|(f, _)| !self.state.albums.contains_key(**f) && !by_name.contains_key(&scan.names[**f]))
                .map(|(f, now)| (now.iter().filter(|s| had.contains(**s)).count(), now.len(), *f))
                .max_by_key(|(same, _, _)| *same);
            if let Some((same, now, new)) = best
                && same * 2 >= had.len()
                && same * 2 >= now
            {
                let album = self.state.albums.remove(&old).expect("listed above");
                let placed = self.state.placed.remove(&old).expect("checked above");
                self.state.albums.insert(new.into(), album);
                self.state.placed.insert(new.into(), placed);
            }
        }
    }

    /// A photo that left a folder but is still elsewhere in the collection was moved, so it leaves
    /// the old album. One that is gone from the disk altogether is left alone in Immich.
    fn take_out_moved(
        &mut self,
        immich: &Immich,
        unread: &HashSet<String>,
        disk: &BTreeMap<&str, BTreeSet<&str>>,
        in_root: &HashSet<&str>,
        current: &HashMap<String, String>,
    ) -> Result<()> {
        // Only once it has arrived in its new place.
        let arrived: HashSet<String> = disk
            .iter()
            .flat_map(|(f, shas)| shas.iter().filter(|s| self.state.placed.get(*f).is_some_and(|p| p.contains(**s))))
            .chain(in_root)
            .map(|s| s.to_string())
            .collect();
        for (folder, album) in &self.state.albums {
            let Some(placed) = self.state.placed.get_mut(folder) else { continue };
            if unread.contains(folder) {
                continue;
            }
            let here = disk.get(folder.as_str());
            let left: Vec<String> =
                placed.iter().filter(|s| here.is_none_or(|h| !h.contains(s.as_str())) && arrived.contains(*s)).cloned().collect();
            if left.is_empty() {
                continue;
            }
            // Copies of a folder share its album.
            let shared: HashSet<&str> = self
                .state
                .albums
                .iter()
                .filter(|(f, a)| *f != folder && a.id == album.id)
                .filter_map(|(f, _)| disk.get(f.as_str()))
                .flatten()
                .copied()
                .collect();
            let assets = if current.contains_key(&album.id) { immich.find(&left)? } else { HashMap::new() };
            let ids: HashMap<&String, &String> =
                assets.iter().filter(|(sha, _)| !shared.contains(sha.as_str())).map(|(sha, id)| (id, sha)).collect();
            let done = if ids.is_empty() {
                Vec::new()
            } else {
                match immich.remove(&album.id, &ids.keys().map(|s| s.to_string()).collect::<Vec<_>>()) {
                    Ok(done) => done,
                    Err(e) => {
                        self.store.warn(&format!("cannot take moved photos out of \"{}\": {e:#}", album.name));
                        continue;
                    }
                }
            };
            if !done.is_empty() {
                self.store.log(&format!("{}: took out {} that moved to another folder", album.name, done.len()));
            }
            let kept: HashSet<&String> = ids.iter().filter(|(id, _)| !done.contains(id)).map(|(_, sha)| *sha).collect();
            for sha in left.iter().filter(|s| !kept.contains(s)) {
                placed.remove(sha);
            }
        }
        Ok(())
    }
}

/// Checks the key before installing. Returns (missing, can it delete photos).
pub fn check_key(cfg: &Config, details: bool) -> Result<(Vec<&'static str>, bool)> {
    let has = Immich::new(&cfg.url, &cfg.key).key_permissions()?;
    if has.is_empty() {
        bail!("Immich reports no permissions for this API key");
    }
    let has = |p: &str| has.iter().any(|h| h == p || h == "all");
    let extra = crate::immich::DETAIL_PERMISSIONS.into_iter().filter(|_| details);
    let needed = crate::immich::PERMISSIONS.into_iter().chain(extra);
    Ok((needed.filter(|p| !has(p)).collect(), has("asset.delete")))
}
