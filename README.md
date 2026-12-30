# Immich Album Keeper

A small Windows service that gives every photo folder its own [Immich](https://immich.app) album and keeps the albums matching the folders.

It works next to [Immich Folder Watch](https://github.com/VoltKraft/immich-folder-watch), which uploads the photos. In its upload-only modes, Folder Watch puts everything from one watched folder in a single album (or none). Album Keeper sorts the uploaded photos into albums:

| On disk | Album in Immich |
| --- | --- |
| `Scans\1975\Christmas\a.jpg` | 1975 / Christmas |
| `Scans\1976\Christmas\b.jpg` | 1976 / Christmas |
| `Scans\Backup\1975\Christmas\a.jpg` (a copy) | 1975 / Christmas |
| `Scans\c.jpg` | none |

Neither project is part of Immich.

## What it does

Every five minutes it compares the folders with Immich. Photos are recognised by checksum, so nothing is uploaded twice.

- **New photo:** added to its folder's album once Folder Watch has uploaded it.
- **Photo moved to another folder:** moved to the other album.
- **Folder renamed or moved:** its album is renamed.
- **Copy of a folder:** shares the original's album instead of getting one of its own. A copy has the same folder name and mostly the same files; the one nearest the top is the original.
- **Photo or folder deleted on disk:** nothing changes in Immich.
- **Your changes in Immich win:** an album you rename keeps your name, a photo you take out of an album stays out, and an album you delete is not made again.

Hidden folders, such as Picasa's `.picasaoriginals`, get no album.

It never uploads or deletes a photo, never changes your files, and never deletes an album. If you move everything out of a folder into one that already has an album, the old album is left empty for you to delete.

## Install

1. Set up Immich Folder Watch with the mode **Upload everything in the folder** or **Upload new files only**, with **Include subdirectories** on. Leave the album name empty, unless you also want one album with everything. Two-way sync is refused, because it manages albums itself.
2. The API key in Folder Watch needs `asset.upload`, `album.read`, `album.create`, `album.update`, `albumAsset.create` and `albumAsset.delete` (this one takes a photo out of an album; it does not delete the photo).
3. Download `immich-album-keeper.exe` from [Releases](https://github.com/Alekzanther/immich-album-keeper/releases) and run it. It lists the albums it would make and asks before it installs.

The program is not code-signed, so Windows SmartScreen may warn about it.

Server address, API key and folders are read from Folder Watch's `config.yaml` on every pass, so you only change them there.

## Dates, places and descriptions (optional)

Scanned photos carry the day they were scanned, or an impossible date. Put a file called `photo-details.json` next to the program before you run it, and it is installed too:

```json
{
  "Christmas 1975": {
    "date": "1975-12-24",
    "keep": ["1975-12-01", "1976-01-31"],
    "place": [59.91, 10.75],
    "zone": "Europe/Oslo",
    "description": "Christmas 1975 (approximate date)"
  }
}
```

- The name is the album name, or just the folder's own name. Every field is optional.
- `date` replaces dates outside the `keep` period. Photos in a folder get times one minute apart from noon, in file name order.
- `place` (latitude, longitude) needs the time `zone` there, so that the time of day stays as it is.
- `place` and `description` are only filled in where they are missing.
- The change is made in Immich, not in your files. Each photo is handled once, so what you change afterwards stays. `state.json` keeps the date it had before.
- The API key also needs `asset.read` and `asset.update`.

## Commands

```
immich-album-keeper             show the albums, then install the service
immich-album-keeper preview     only show the albums
immich-album-keeper status      show whether the service runs, and its latest log lines
immich-album-keeper uninstall   remove the service (albums and photos stay)
immich-album-keeper run         run in this window instead of as a service
```

To upgrade, run the new exe. Program, state and log are in `C:\Program Files\Immich Album Keeper`.

## Good to know

- The service runs as LocalSystem, so it can't see mapped network drives.
- OneDrive files that are only in the cloud are skipped and logged. Choose *Always keep on this device* for the photo folder.
- The first pass reads every photo once to compute checksums. After that, only new and changed files are read.
- Behind CrowdSec or a similar firewall, use 0.2.1 or later: 0.2.0 asked for photo details one by one, which looks like a crawler and can get the household's address blocked.
- Tested with Immich 3.4.2 and Folder Watch 3.0.4's config format.

## Development

`cargo test` runs the album logic against a mock Immich. `tests/service.ps1` installs and exercises the real Windows service, and is meant for CI. `run` also works on Linux, given `--config`.

MIT licensed.
