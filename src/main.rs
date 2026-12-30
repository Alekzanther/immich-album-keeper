use anyhow::{Context, Result, bail};
use immich_album_keeper::{config, details, keeper::{self, Keeper, Stop}, store::Store};
use std::{io::{Write, stdin, stdout}, path::PathBuf, time::Duration};

#[cfg(windows)]
mod service;

const USAGE: &str = "\
Immich Album Keeper: gives every photo folder its own Immich album and keeps them matching.

  immich-album-keeper             show the albums, then install the service
  immich-album-keeper preview     only show the albums
  immich-album-keeper status      show whether the service runs, and its latest log lines
  immich-album-keeper uninstall   remove the service (albums and photos stay)
  immich-album-keeper run         run in this window instead of as a service

Options:
  --config FILE       Immich Folder Watch's config.yaml (default: the current user's)
  --data DIR          where to keep state and log (for run; default: data next to the program)
  --interval-secs N   seconds between passes (default 300)
  --yes               do not ask

A photo-details.json next to the program is installed too; see the README.";

#[derive(Clone)]
struct Options {
    command: String,
    config: PathBuf,
    data: PathBuf,
    interval: u64,
    yes: bool,
    /// Started by double-click or in a window of its own: wait before it closes.
    pause: bool,
}

fn options() -> Result<Options> {
    let mut args = std::env::args().skip(1).peekable();
    let command = match args.peek() {
        Some(a) if !a.starts_with("--") => args.next().unwrap_or_default(),
        _ => String::new(),
    };
    let appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    let exe_dir = std::env::current_exe()?.parent().map(PathBuf::from).unwrap_or_default();
    let mut o = Options {
        pause: command.is_empty(),
        command: if command.is_empty() { "install".into() } else { command },
        config: appdata.join("Immich Folder Watch").join("config.yaml"),
        data: exe_dir.join("data"),
        interval: 300,
        yes: false,
    };
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--config" => o.config = std::path::absolute(value()?)?,
            "--data" => o.data = std::path::absolute(value()?)?,
            "--interval-secs" => o.interval = value()?.parse::<u64>()?.max(1),
            "--yes" => o.yes = true,
            "--pause" => o.pause = true,
            "--help" => o.command = "help".into(),
            _ => bail!("unknown option {a}\n\n{USAGE}"),
        }
    }
    Ok(o)
}

#[cfg(windows)]
fn ask(question: &str) -> bool {
    print!("{question} (y/n): ");
    let _ = stdout().flush();
    let mut line = String::new();
    let _ = stdin().read_line(&mut line);
    line.trim().to_lowercase().starts_with(['y', 'j'])
}

/// A photo-details.json next to the program is installed with it.
fn new_details() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(details::FILE))
}

fn preview(o: &Options) -> Result<()> {
    let cfg = config::load(&o.config)?;
    let scan = keeper::scan(&cfg.sources, None)?;
    let albums = keeper::preview(&scan);
    println!("Photos  Album");
    for (name, n) in &albums {
        println!("{n:>6}  {name}");
    }
    let in_albums: usize = albums.values().sum();
    println!("\n{in_albums} photos in {} albums.", albums.len());
    if scan.copies > 0 {
        println!("{} folders are copies of another one and share its album.", scan.copies);
    }
    let loose = scan.without_album();
    if loose > 0 {
        println!("{loose} photos are directly in the main folder and get no album.");
    }
    let details = details::load(&new_details()?)?;
    if let Some(d) = &details {
        println!("\n{} has dates, places or descriptions for {} folders.", details::FILE, d.len());
        let known = |name: &str| scan.names.iter().any(|(f, n)| n == name || std::path::Path::new(f).ends_with(name));
        for name in d.keys().filter(|n| !known(n)) {
            println!("  No folder is called \"{name}\".");
        }
    }
    let (missing, can_delete) = keeper::check_key(&cfg, details.is_some())?;
    if !missing.is_empty() {
        println!("\nThe API key in Folder Watch lacks: {}. Add them in Immich.", missing.join(", "));
    }
    if can_delete {
        println!("\nNote: the API key is allowed to delete photos. Nothing here needs that; you can take it away in Immich.");
    }
    Ok(())
}

fn run(o: &Options) -> Result<()> {
    let mut keeper = Keeper::new(o.config.clone(), Store::open(&o.data, true)?);
    keeper.run(Duration::from_secs(o.interval), &Stop::default());
    Ok(())
}

fn execute(o: &Options) -> Result<()> {
    match o.command.as_str() {
        "preview" => preview(o),
        "run" => run(o),
        #[cfg(windows)]
        "service" => service::start(o.clone()),
        #[cfg(windows)]
        "install" => {
            if !o.yes {
                preview(o)?;
                if !ask("\nInstall the service that creates these albums and keeps them up to date?") {
                    println!("Nothing was changed.");
                    return Ok(());
                }
            }
            service::install(o)
        }
        #[cfg(windows)]
        "status" => service::status(),
        #[cfg(windows)]
        "uninstall" => service::uninstall(),
        "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => bail!("cannot do \"{other}\" here\n\n{USAGE}"),
    }
}

fn main() {
    let (pause, result) = match options() {
        Ok(o) => (o.pause, execute(&o)),
        Err(e) => (false, Err(e)),
    };
    if let Err(e) = &result {
        eprintln!("\nError: {e:#}");
    }
    if pause {
        print!("\nPress Enter to close.");
        let _ = stdout().flush();
        let _ = stdin().read_line(&mut String::new());
    }
    std::process::exit(result.is_err() as i32);
}
