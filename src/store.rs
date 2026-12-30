//! What we remember between runs, plus the log file.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    pub server: String,
    /// File path -> checksum, so only new or changed files are read.
    pub files: BTreeMap<String, FileRow>,
    /// Folder path -> its album.
    pub albums: BTreeMap<String, AlbumRow>,
    /// Folder path -> checksums we have put in its album. Never added a second time,
    /// so a photo taken out of an album in Immich stays out.
    pub placed: BTreeMap<String, BTreeSet<String>>,
    /// Checksum -> the date, place and description we filled in.
    pub given: BTreeMap<String, Given>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Given {
    /// Which version of the folder's entry in photo-details.json was used.
    pub entry: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// The date Immich showed before we changed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<(f64, f64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct FileRow {
    pub size: u64,
    pub mtime: u64,
    pub sha1: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct AlbumRow {
    pub id: String,
    /// The name we gave it. If Immich has another name, someone renamed it there and we leave it.
    pub name: String,
}

pub struct Store {
    dir: PathBuf,
    echo: bool,
    warned: Mutex<HashSet<String>>,
    /// Checksum of state.json as it is on disk.
    saved: Mutex<Option<Vec<u8>>>,
}

impl Store {
    pub fn open(dir: &Path, echo: bool) -> Result<Self> {
        fs::create_dir_all(dir)?;
        Ok(Self { dir: dir.into(), echo, warned: Mutex::default(), saved: Mutex::default() })
    }

    pub fn load(&self) -> State {
        let path = self.dir.join("state.json");
        let Ok(text) = fs::read(&path) else { return State::default() };
        *self.saved.lock().unwrap() = Some(Sha1::digest(&text).to_vec());
        serde_json::from_slice(&text).unwrap_or_else(|e| {
            self.log(&format!("state.json is damaged ({e}); starting over, existing albums are reused by name"));
            let _ = fs::rename(&path, self.dir.join("state.damaged.json"));
            State::default()
        })
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Saves while the file list is lent out in `files`.
    pub fn save_with_files(&self, state: &mut State, files: &State) -> Result<()> {
        state.files = files.files.clone();
        let result = self.save(state);
        state.files.clear();
        result
    }

    /// Only written if something changed. Written to a temporary file first, so a power cut cannot
    /// leave half a file.
    pub fn save(&self, state: &State) -> Result<()> {
        let (path, tmp) = (self.dir.join("state.json"), self.dir.join("state.json.tmp"));
        let text = serde_json::to_vec(state)?;
        let sum = Some(Sha1::digest(&text).to_vec());
        let mut saved = self.saved.lock().unwrap();
        if *saved == sum && path.exists() {
            return Ok(());
        }
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&text)?;
        f.sync_all()?;
        drop(f);
        fs::rename(tmp, path)?;
        *saved = sum;
        Ok(())
    }

    pub fn log(&self, line: &str) {
        let line = format!("{}  {line}", timestamp());
        if self.echo {
            println!("{line}");
        }
        let path = self.dir.join("keeper.log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
            let _ = fs::rename(&path, self.dir.join("keeper.old.log"));
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }

    /// Logs a problem once, not on every pass while it lasts.
    pub fn warn(&self, line: &str) {
        if self.warned.lock().unwrap().insert(line.to_string()) {
            self.log(&format!("WARNING: {line}"));
        }
    }

    pub fn clear_warnings(&self) {
        self.warned.lock().unwrap().clear();
    }
}

/// "2026-12-30 17:05:09Z"
fn timestamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let (days, s) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Howard Hinnant's civil_from_days
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}
