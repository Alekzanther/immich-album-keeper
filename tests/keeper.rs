mod mock;
use immich_album_keeper::{config, keeper::{Keeper, Stop}, store::Store};
use mock::Mock;
use sha1::{Digest, Sha1};
use std::{fs, path::PathBuf};
use tempfile::TempDir;

struct Bench {
    tmp: TempDir,
    mock: Mock,
    keeper: Keeper,
}

impl Bench {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let mock = Mock::start("127.0.0.1:0");
        fs::create_dir_all(tmp.path().join("bilder")).unwrap();
        let yaml = format!(
            "immich:\n  serverApiUrl: {}\n  apiKey: k\nwatch:\n  sources:\n  - path: '{}'\n    albumName: Allt\n    extensions:\n    - .jpg\n    syncMode: uploadAll\n",
            mock.url, tmp.path().join("bilder").display()
        );
        fs::write(tmp.path().join("config.yaml"), yaml).unwrap();
        let keeper = Self::keeper(&tmp);
        Self { tmp, mock, keeper }
    }
    fn keeper(tmp: &TempDir) -> Keeper {
        Keeper::new(tmp.path().join("config.yaml"), Store::open(&tmp.path().join("data"), false).unwrap())
    }
    fn at(&self, p: &str) -> PathBuf {
        self.tmp.path().join("bilder").join(p)
    }
    /// Writes a photo; `uploaded` says whether Folder Watch has sent it.
    fn photo(&self, path: &str, content: &str, uploaded: bool) {
        fs::create_dir_all(self.at(path).parent().unwrap()).unwrap();
        fs::write(self.at(path), content).unwrap();
        if uploaded {
            let sum: String = Sha1::digest(content).iter().map(|b| format!("{b:02x}")).collect();
            self.mock.data.lock().unwrap().uploaded.insert(sum);
        }
    }
    fn mv(&self, from: &str, to: &str) {
        fs::create_dir_all(self.at(to).parent().unwrap()).unwrap();
        fs::rename(self.at(from), self.at(to)).unwrap();
    }
    fn pass(&mut self) {
        let cfg = config::load(&self.keeper.config_path).unwrap();
        self.keeper.pass(&cfg, &Stop::default()).unwrap();
    }
    fn albums(&self) -> Vec<(String, usize)> {
        let mut a: Vec<_> = self.mock.data.lock().unwrap().albums.values().map(|(n, s)| (n.clone(), s.len())).collect();
        a.sort();
        a
    }
    fn is(&self, expected: &[(&str, usize)]) {
        assert_eq!(self.albums(), expected.iter().map(|(n, c)| (n.to_string(), *c)).collect::<Vec<_>>());
    }
    fn writes(&self) -> usize {
        self.mock.data.lock().unwrap().writes
    }
    fn restart(&mut self) {
        self.keeper = Self::keeper(&self.tmp);
    }
}

#[test]
fn folders_become_albums_and_a_second_pass_changes_nothing() {
    let mut b = Bench::new();
    b.photo("lös.jpg", "0", true);
    b.photo("1975/Jul/a.JPG", "1", true);
    b.photo("1975/Jul/b.jpg", "2", false);
    b.photo("1976/Jul/a.jpg", "3", true);
    b.photo("1976/Jul/samma.jpg", "1", true);
    b.photo("1976/Jul/anteckning.txt", "x", true);
    b.photo("1976/Jul/.picasaoriginals/a.jpg", "original", true);
    b.photo("Åre på påsk/a.jpg", "4", true);
    b.pass();
    b.is(&[("1975 / Jul", 1), ("1976 / Jul", 2), ("Åre på påsk", 1)]);
    let writes = b.writes();
    b.restart();
    b.pass();
    assert_eq!(b.writes(), writes);
    b.photo("1975/Jul/b.jpg", "2", true);
    b.pass();
    b.is(&[("1975 / Jul", 2), ("1976 / Jul", 2), ("Åre på påsk", 1)]);
}

#[test]
fn moved_photo_changes_album() {
    let mut b = Bench::new();
    for (p, c) in [("A/1.jpg", "1"), ("A/2.jpg", "2"), ("A/3.jpg", "3"), ("B/4.jpg", "4")] {
        b.photo(p, c, true);
    }
    b.pass();
    b.mv("A/1.jpg", "B/1.jpg");
    b.mv("A/2.jpg", "2.jpg"); // to the main folder
    b.pass();
    b.is(&[("A", 1), ("B", 2)]);
}

#[test]
fn renamed_folder_keeps_its_album() {
    let mut b = Bench::new();
    for i in 0..5 {
        b.photo(&format!("1975/Jul/{i}.jpg"), &i.to_string(), true);
    }
    b.pass();
    let id = b.mock.data.lock().unwrap().albums.keys().next().unwrap().clone();
    b.mv("1975", "1975 Örebro");
    b.photo("1975 Örebro/Jul/ny.jpg", "ny", true);
    b.pass();
    b.is(&[("1975 Örebro / Jul", 6)]);
    assert!(b.mock.data.lock().unwrap().albums.contains_key(&id));
}

#[test]
fn choices_made_in_immich_are_respected() {
    let mut b = Bench::new();
    for (p, c) in [("A/1.jpg", "1"), ("A/2.jpg", "2"), ("B/3.jpg", "3"), ("C/4.jpg", "4")] {
        b.photo(p, c, true);
    }
    b.pass();
    {
        let mut d = b.mock.data.lock().unwrap();
        let id = |d: &mock::Data, n: &str| d.albums.iter().find(|(_, a)| a.0 == n).unwrap().0.clone();
        let (a, bb, c) = (id(&d, "A"), id(&d, "B"), id(&d, "C"));
        d.albums.get_mut(&a).unwrap().1.pop_first(); // photo taken out
        d.albums.get_mut(&bb).unwrap().0 = "Mitt namn".into(); // album renamed
        d.albums.remove(&c); // album deleted
    }
    b.photo("B/5.jpg", "5", true);
    b.photo("C/6.jpg", "6", true);
    b.restart();
    b.pass();
    b.is(&[("A", 1), ("Mitt namn", 2)]);
    b.mv("B", "B2"); // a renamed folder must not undo his name either
    b.pass();
    b.is(&[("A", 1), ("Mitt namn", 2)]);
}

#[test]
fn deleted_files_and_missing_disk_change_nothing_in_immich() {
    let mut b = Bench::new();
    for (p, c) in [("A/1.jpg", "1"), ("A/2.jpg", "2"), ("B/3.jpg", "3")] {
        b.photo(p, c, true);
    }
    b.pass();
    let writes = b.writes();
    fs::remove_file(b.at("A/1.jpg")).unwrap();
    fs::remove_dir_all(b.at("B")).unwrap();
    b.pass();
    fs::rename(b.at(""), b.tmp.path().join("bort")).unwrap();
    let cfg = config::load(&b.keeper.config_path).unwrap();
    assert!(b.keeper.pass(&cfg, &Stop::default()).is_err());
    fs::rename(b.tmp.path().join("bort"), b.at("")).unwrap();
    b.pass();
    b.is(&[("A", 2), ("B", 1)]);
    assert_eq!(b.writes(), writes);
}

#[test]
fn upload_only_key_still_adds_and_catches_up_later() {
    let mut b = Bench::new();
    for (p, c) in [("A/1.jpg", "1"), ("A/2.jpg", "2"), ("B/3.jpg", "3")] {
        b.photo(p, c, true);
    }
    b.pass();
    b.mock.data.lock().unwrap().refuse = vec!["DELETE", "PATCH"];
    b.mv("A/1.jpg", "B/1.jpg");
    b.pass();
    b.is(&[("A", 2), ("B", 2)]);
    b.mock.data.lock().unwrap().refuse.clear();
    b.pass();
    b.is(&[("A", 1), ("B", 2)]);
}

#[test]
fn damaged_state_reuses_albums() {
    let mut b = Bench::new();
    b.photo("A/1.jpg", "1", true);
    b.pass();
    fs::write(b.tmp.path().join("data/state.json"), "{half").unwrap();
    b.restart();
    b.pass();
    b.is(&[("A", 1)]);
}

#[test]
fn copies_of_a_folder_share_its_album() {
    let mut b = Bench::new();
    let six = ["11", "222", "3333", "44444", "555555", "6666666"];
    for (i, c) in six.iter().enumerate() {
        for dir in ["Oslo", "Bilder/Oslo", "Bilder/USB/Oslo"] {
            b.photo(&format!("{dir}/{i}.jpg"), c, true);
        }
        // Same folder and file names, but other photos.
        b.photo(&format!("Bilder/Annat/Oslo/{i}.jpg"), &format!("annat {c}"), true);
        b.photo(&format!("Bilder/USB/Rom/{i}.jpg"), &format!("rom {c}"), true);
        b.photo(&format!("USB/Rom/{i}.jpg"), &format!("rom {c}"), true);
    }
    b.pass();
    b.is(&[("Bilder / Annat / Oslo", 6), ("Oslo", 6), ("USB / Rom", 6)]);

    // Deleting from one side, and adding to one side, neither splits nor empties the album.
    fs::remove_file(b.at("Oslo/0.jpg")).unwrap();
    b.photo("Bilder/Oslo/ny.jpg", "ny bild", true);
    b.pass();
    b.is(&[("Bilder / Annat / Oslo", 6), ("Oslo", 7), ("USB / Rom", 6)]);

    // The original decides the name; renaming or removing copies changes nothing.
    b.mv("Oslo", "Åbo");
    b.pass();
    b.is(&[("Bilder / Annat / Oslo", 6), ("USB / Rom", 6), ("Åbo", 7)]);
    b.mv("USB/Rom", "Rom");
    b.pass();
    b.is(&[("Bilder / Annat / Oslo", 6), ("Rom", 6), ("Åbo", 7)]);
    fs::remove_dir_all(b.at("Bilder/USB")).unwrap();
    let writes = b.writes();
    b.pass();
    b.restart();
    b.pass();
    b.is(&[("Bilder / Annat / Oslo", 6), ("Rom", 6), ("Åbo", 7)]);
    assert_eq!(b.writes(), writes);
}

#[test]
fn renamed_backup_folder_leaves_the_albums_alone() {
    let mut b = Bench::new();
    for (i, c) in ["11", "222", "3333"].iter().enumerate() {
        b.photo(&format!("Oslo/{i}.jpg"), c, true);
        b.photo(&format!("Bilder/Oslo/{i}.jpg"), c, true);
    }
    b.pass();
    b.mv("Bilder", "Arkiv");
    b.pass();
    b.pass();
    b.is(&[("Oslo", 3)]);
    fs::remove_dir_all(b.at("Oslo")).unwrap(); // only the copy is left
    b.pass();
    b.is(&[("Oslo", 3)]);
}

#[test]
fn details_are_filled_in_once_and_only_where_needed() {
    let mut b = Bench::new();
    for (p, c) in [("Oslo/IMG_10.jpg", "ten"), ("Oslo/IMG_9.jpg", "nine"), ("Oslo/IMG_11.jpg", "eleven"), ("Kopior/Oslo/IMG_9.jpg", "nine"), ("Rom/1.jpg", "rom")] {
        b.photo(p, c, true);
    }
    let id = |c: &str| format!("asset-{}", Sha1::digest(c).iter().map(|b| format!("{b:02x}")).collect::<String>());
    let get = |b: &Bench, c: &str, k: &str| b.mock.data.lock().unwrap().photos.get(&id(c)).map(|p| p[k].clone()).unwrap_or_default();
    let set = |b: &Bench, c: &str, v: serde_json::Value| { b.mock.data.lock().unwrap().photos.insert(id(c), v); };
    let file = |b: &Bench, text: &str| fs::write(b.tmp.path().join("data/photo-details.json"), text).unwrap();
    set(&b, "ten", serde_json::json!({ "dateTimeOriginal": "4501-01-01T00:00:00.000+00:00", "description": "Hans text" }));
    set(&b, "eleven", serde_json::json!({ "dateTimeOriginal": "1974-08-01T10:00:00.000+00:00", "latitude": 1.0, "longitude": 2.0 }));
    set(&b, "rom", serde_json::json!({ "description": "x" })); // not read by Immich yet: no date
    file(&b, r#"{"Oslo": {"date": "1974-07-16", "keep": ["1974-06-01", "1974-08-31"], "place": [59.9, 10.7], "zone": "Europe/Oslo", "description": "Oslo-74"}, "Rom": {"place": [41.9, 12.5], "zone": "Europe/Rome"}}"#);
    b.pass();
    assert_eq!(get(&b, "nine", "dateTimeOriginal"), "1974-07-16T12:00:00.000+01:00");
    assert_eq!(get(&b, "ten", "dateTimeOriginal"), "1974-07-16T12:01:00.000+01:00"); // file name order
    assert_eq!(get(&b, "eleven", "dateTimeOriginal"), "1974-08-01T10:00:00.000+00:00"); // believable, kept
    assert_eq!((get(&b, "nine", "latitude"), get(&b, "eleven", "latitude")), (59.9.into(), 1.0.into()));
    assert_eq!((get(&b, "nine", "description"), get(&b, "ten", "description")), ("Oslo-74".into(), "Hans text".into()));
    assert_eq!(get(&b, "rom", "latitude"), serde_json::Value::Null);
    set(&b, "rom", serde_json::json!({ "dateTimeOriginal": "2013-04-07T14:00:00.000+00:00" }));
    b.pass();
    assert_eq!(get(&b, "rom", "latitude"), 41.9);
    assert_eq!(get(&b, "rom", "dateTimeOriginal"), "2013-04-07T14:00:00.000+02:00"); // same time on the clock

    let writes = b.writes();
    b.restart();
    b.pass();
    assert_eq!(b.writes(), writes);

    // He corrects one date himself; then the file is corrected. His stays, ours follow.
    b.mock.data.lock().unwrap().photos.get_mut(&id("nine")).unwrap()["dateTimeOriginal"] = "1973-05-01T08:00:00.000+00:00".into();
    file(&b, r#"{"Oslo": {"date": "1975-07-16", "keep": ["1975-06-01", "1975-08-31"], "place": [60.0, 11.0], "zone": "Europe/Oslo", "description": "Oslo-75"}}"#);
    b.pass();
    assert_eq!(get(&b, "nine", "dateTimeOriginal"), "1973-05-01T08:00:00.000+01:00"); // still 08:00
    assert_eq!(get(&b, "ten", "dateTimeOriginal"), "1975-07-16T12:01:00.000+01:00");
    assert_eq!((get(&b, "nine", "latitude"), get(&b, "eleven", "latitude")), (60.0.into(), 1.0.into()));
    assert_eq!((get(&b, "nine", "description"), get(&b, "ten", "description")), ("Oslo-75".into(), "Hans text".into()));

    // A mistake in the file is reported and does not stop the albums.
    file(&b, r#"{"Oslo": {"date": "1975-7-16"}}"#);
    b.photo("Bergen/1.jpg", "bergen", true);
    let cfg = config::load(&b.keeper.config_path).unwrap();
    assert!(b.keeper.pass(&cfg, &Stop::default()).is_err());
    b.is(&[("Bergen", 1), ("Oslo", 3), ("Rom", 1)]);
}

#[test]
fn many_photos_are_not_asked_for_one_by_one() {
    let mut b = Bench::new();
    for i in 0..130 {
        b.photo(&format!("Oslo/{i}.jpg"), &format!("photo {i}"), true);
    }
    let hidden: Vec<_> = b.mock.data.lock().unwrap().uploaded.iter().take(30).map(|s| format!("asset-{s}")).collect();
    b.mock.data.lock().unwrap().unlisted.extend(hidden);
    fs::write(b.tmp.path().join("data/photo-details.json"), r#"{"Oslo": {"description": "Oslo"}}"#).unwrap();
    let done = |b: &Bench| b.mock.data.lock().unwrap().photos.values().filter(|p| p["description"] == "Oslo").count();
    b.pass();
    assert_eq!((done(&b), b.mock.data.lock().unwrap().gets), (125, 25)); // 100 listed, 25 one by one
    b.pass();
    assert_eq!((done(&b), b.mock.data.lock().unwrap().gets), (130, 30));
}

#[test]
fn state_is_only_written_when_something_changed() {
    let mut b = Bench::new();
    b.photo("A/1.jpg", "1", true);
    b.pass();
    let state = b.tmp.path().join("data/state.json");
    let written = |s: &PathBuf| fs::metadata(s).unwrap().modified().unwrap();
    let first = written(&state);
    std::thread::sleep(std::time::Duration::from_millis(30));
    b.pass();
    b.restart();
    b.pass();
    assert_eq!(written(&state), first);
    b.photo("A/2.jpg", "2", true);
    b.pass();
    assert!(written(&state) > first);
    fs::remove_file(&state).unwrap();
    b.pass();
    assert!(state.exists());
}
