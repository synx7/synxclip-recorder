//! Discover installed games. Startup only needs paths, including when started in the tray.
use crate::{
    cache::{Cache, FileKey},
    windows,
};
use rune::Pixels;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct Game {
    pub path: PathBuf,
    pub name: String,
    pub store: &'static str,
    /// Launcher image files, best first. Empty when there is nothing to decode.
    pub sources: Vec<PathBuf>,
    /// Decoded only while a cover for this game is on screen.
    pub art: Option<Pixels>,
}

/// True while the work is still wanted.
pub type Flag = Arc<AtomicBool>;

/// Launcher artwork for the covers on screen. A game leaving the screen drops
/// its request, so the queue never holds more than one entry per visible cover.
#[derive(Default)]
pub struct Artwork {
    visible: BTreeMap<PathBuf, Flag>,
    queue: Arc<Mutex<Queue>>,
}
// Covers are 320x180 RGBA. The 16 recent ones take at most 3.5 MiB and make
// scrolling back a short way instant.
#[derive(Default)]
struct Queue {
    recent: Cache<Pixels, 16>,
    pending: VecDeque<Request>,
    running: bool,
}
struct Request {
    game: PathBuf,
    sources: Vec<PathBuf>,
    wanted: Flag,
}
pub struct Loaded {
    pub game: PathBuf,
    pub art: Option<Pixels>,
    wanted: Flag,
}
impl Loaded {
    pub fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }
}
impl Artwork {
    /// Mark a cover as visible and queue its artwork, replacing older requests.
    pub fn show(&mut self, game: &Path, sources: &[PathBuf]) {
        self.hide(game);
        let wanted = Arc::new(AtomicBool::new(true));
        self.visible.insert(game.into(), wanted.clone());
        if !sources.is_empty() {
            self.queue.lock().unwrap().pending.push_back(Request {
                game: game.into(),
                sources: sources.into(),
                wanted,
            });
        }
    }
    pub fn hide(&mut self, game: &Path) {
        if let Some(wanted) = self.visible.remove(game) {
            wanted.store(false, Ordering::Release);
            self.queue
                .lock()
                .unwrap()
                .pending
                .retain(|r| r.wanted.load(Ordering::Acquire));
        }
    }
    pub fn visible(&self) -> Vec<PathBuf> {
        self.visible.keys().cloned().collect()
    }
    pub fn clear(&mut self) {
        for wanted in self.visible.values() {
            wanted.store(false, Ordering::Release);
        }
        *self = Self::default();
    }
    /// The queue's only decoder, or None when it is idle or already running.
    pub fn worker(&self) -> Option<Decoder> {
        let mut queue = self.queue.lock().unwrap();
        if queue.running || queue.pending.is_empty() {
            return None;
        }
        queue.running = true;
        Some(Decoder(self.queue.clone()))
    }
}
/// Must be run once obtained. It ends when the queue is empty.
pub struct Decoder(Arc<Mutex<Queue>>);
impl Decoder {
    pub fn run(self, decode: impl Fn(&Path) -> Option<Pixels>, mut done: impl FnMut(Loaded)) {
        while let Some(request) = self.next() {
            let art = request.sources.iter().find_map(|file| {
                if !request.wanted.load(Ordering::Acquire) {
                    return None;
                }
                self.load(file, &decode)
            });
            if request.wanted.load(Ordering::Acquire) {
                done(Loaded {
                    game: request.game,
                    art,
                    wanted: request.wanted,
                });
            }
        }
    }
    fn next(&self) -> Option<Request> {
        // Stop under the same lock that accepts requests, so none is stranded.
        let mut queue = self.0.lock().unwrap();
        let next = queue.pending.pop_front();
        queue.running = next.is_some();
        next
    }
    fn load(&self, file: &Path, decode: impl Fn(&Path) -> Option<Pixels>) -> Option<Pixels> {
        let key = FileKey::read(file)?;
        let recent = self.0.lock().unwrap().recent.get(&key);
        if recent.is_some() {
            return recent;
        }
        let art = decode(file)?;
        self.0.lock().unwrap().recent.insert(key, art.clone());
        Some(art)
    }
}

fn cancelled(wanted: Option<&AtomicBool>) -> bool {
    wanted.is_some_and(|w| !w.load(Ordering::Acquire))
}

fn read(path: &Path) -> Option<String> {
    (path.metadata().ok()?.len() <= 16_777_216).then(|| fs::read_to_string(path).ok())?
}

fn installations(input: &str) -> Vec<Value> {
    let mut latest = BTreeMap::new();
    for row in input
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        if let Some(id) = row["installationId"].as_str() {
            latest.insert(id.to_owned(), row);
        }
    }
    latest
        .into_values()
        .filter(|v| v["complete"] == true && v["deleted"] != true)
        .collect()
}

fn epic(root: &Path, games: &mut Vec<Game>, wanted: Option<&AtomicBool>) {
    let Some(entries) = read(&root.join("installations.jsonl")) else {
        return;
    };
    let catalog: Value = read(&root.join("cache/prod/catalog-cache.json"))
        .and_then(|data| serde_json::from_str(&data).ok())
        .unwrap_or_default();
    for row in installations(&entries) {
        if cancelled(wanted) {
            return;
        }
        let (Some(dir), Some(id)) = (row["dir"].as_str(), row["itemId"].as_str()) else {
            continue;
        };
        let base = Path::new(dir);
        if !base.is_absolute() {
            continue;
        }
        let item = &catalog["items"][id]["item"];
        let launch = row["launchExecutable"].as_str().unwrap_or("");
        let path = match row["artifactId"].as_str() {
            Some("Fortnite") => {
                base.join("FortniteGame/Binaries/Win64/FortniteClient-Win64-Shipping.exe")
            }
            Some("Sugar") => base.join("Binaries/Win64/RocketLeague.exe"),
            _ if item["categories"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|tag| tag["path"] == "games"))
                && launch.to_ascii_lowercase().ends_with(".exe")
                && Path::new(launch)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))) =>
            {
                base.join(launch)
            }
            _ => continue,
        };
        if !path.is_file() {
            continue;
        }
        let mut sources = Vec::new();
        if wanted.is_some() {
            let keys = item["keyImages"].as_array();
            sources.extend(
                ["DieselGameBox", "DieselGameBoxTall", "Featured"]
                    .iter()
                    .filter_map(|kind| {
                        let key = keys?.iter().find(|k| k["type"] == *kind)?["md5"].as_str()?;
                        (key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()))
                            .then(|| root.join("images").join(format!("{key}.jpg")))
                    }),
            );
            sources.extend(
                [
                    "FortniteGame/Content/Splash/Splash.bmp",
                    "TAGame/Splash/PCConsole/Splash.bmp",
                ]
                .map(|p| base.join(p)),
            );
            sources.retain(|p| p.is_file());
        }
        let name = item["title"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| synxclip::settings::Settings::game_name(&path));
        games.push(Game {
            path,
            name,
            store: "Epic Games",
            sources,
            art: None,
        });
    }
}
fn fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let mut parts = line.split('"');
        Some((parts.nth(1)?, parts.nth(1)?))
    })
}
fn steam(root: &Path, games: &mut Vec<Game>, wanted: Option<&AtomicBool>) {
    let folders = read(&root.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    let mut libraries = vec![root.to_owned()];
    for (_, value) in fields(&folders).filter(|(k, _)| *k == "path") {
        let path = PathBuf::from(value.replace("\\\\", "\\"));
        if path.is_absolute() && !libraries.iter().any(|p| windows::same_path(&path, p)) {
            libraries.push(path)
        }
    }
    for lib in libraries {
        // Check before touching a library that may be on a sleeping drive.
        if cancelled(wanted) {
            return;
        }
        let apps = lib.join("steamapps");
        let Ok(entries) = fs::read_dir(&apps) else {
            continue;
        };
        for entry in entries.flatten() {
            if cancelled(wanted) {
                return;
            }
            let file = entry.path();
            if file.extension().is_none_or(|x| x != "acf") {
                continue;
            }
            let Some(contents) = read(&file) else {
                continue;
            };
            let values: BTreeMap<_, _> = fields(&contents).collect();
            let (Some(&id), Some(&name), Some(&dir)) = (
                values.get("appid"),
                values.get("name"),
                values.get("installdir"),
            ) else {
                continue;
            };
            if !id.bytes().all(|b| b.is_ascii_digit())
                || ["228980", "431960", "250820"].contains(&id)
                || Path::new(dir).file_name() != Some(dir.as_ref())
            {
                continue;
            }
            let base = apps.join("common").join(dir);
            let path = [
                base.join(format!("{dir}/Binaries/Win64/{dir}-Win64-Shipping.exe")),
                base.join(format!("{dir}.exe")),
                base.join(format!("{}.exe", dir.replace(' ', ""))),
            ]
            .into_iter()
            .find(|p| p.is_file());
            let Some(path) = path else { continue };
            let mut sources = Vec::new();
            if wanted.is_some() {
                let cache = root.join("appcache/librarycache").join(id);
                sources.extend(
                    ["header.jpg", "library_hero.jpg", "library_600x900.jpg"]
                        .map(|f| cache.join(f)),
                );
                sources.retain(|p| p.is_file());
            }
            games.push(Game {
                path,
                name: name.to_string(),
                store: "Steam",
                sources,
                art: None,
            });
        }
    }
}
/// Riot records each installed product in ProgramData.
fn riot(metadata: &Path, games: &mut Vec<Game>, wanted: Option<&AtomicBool>) {
    for entry in fs::read_dir(metadata).into_iter().flatten().flatten() {
        if cancelled(wanted) {
            return;
        }
        let product = entry.file_name().to_string_lossy().into_owned();
        let (name, exe) = match product.split('.').next() {
            Some("valorant") => (
                "VALORANT",
                "ShooterGame/Binaries/Win64/VALORANT-Win64-Shipping.exe",
            ),
            Some("league_of_legends") => ("League of Legends", "Game/League of Legends.exe"),
            _ => continue,
        };
        let settings = entry
            .path()
            .join(format!("{product}.product_settings.yaml"));
        let path = read(&settings).and_then(|text| {
            let value = text
                .lines()
                .find_map(|line| line.trim().strip_prefix("product_install_full_path:"))?;
            Some(Path::new(value.trim().trim_matches('"')).join(exe))
        });
        if let Some(path) = path.filter(|p| p.is_absolute() && p.is_file()) {
            games.push(Game {
                path,
                name: name.into(),
                store: "Riot Games",
                sources: vec![],
                art: None,
            });
        }
    }
}
/// Windows keeps the path of each game that Game Bar has recognized. This
/// covers launchers that synxclip cannot read. Store apps have no path here.
fn recognized_by_windows() -> Vec<PathBuf> {
    crate::startup::read_children(
        windows_sys::core::w!(r"System\GameConfigStore\Children"),
        windows_sys::core::w!("MatchedExeFullPath"),
    )
    .into_iter()
    .map(PathBuf::from)
    .collect()
}
/// Never record these without an explicit choice, even if Game Bar was told
/// that one of them is a game.
pub fn is_other_app(path: &Path) -> bool {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    [
        "chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "discord", "explorer", "vlc",
        "obs64",
    ]
    .iter()
    .any(|app| name.eq_ignore_ascii_case(app))
}
/// Whether a full screen program is a game, judged by its path alone.
pub fn is_game(path: &Path) -> bool {
    if is_other_app(path) {
        return false;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name.to_ascii_lowercase().ends_with("-shipping.exe") {
        return true;
    }
    let folders: Vec<_> = path
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    folders.iter().any(|f| f == "xboxgames")
        || folders.windows(3).any(|f| {
            f[0] == "steamapps"
                && f[1] == "common"
                && !["wallpaper_engine", "steamvr", "steamworks shared"].contains(&&*f[2])
        })
}
fn add_recognized(paths: Vec<PathBuf>, games: &mut Vec<Game>) {
    for path in paths {
        if path.is_absolute()
            && !is_other_app(&path)
            && !games.iter().any(|g| windows::same_path(&g.path, &path))
            && path.is_file()
        {
            games.push(Game {
                name: synxclip::settings::Settings::game_name(&path),
                path,
                store: "Found by Windows",
                sources: vec![],
                art: None,
            });
        }
    }
}
/// `None` finds executables only. Passing a flag also locates artwork files,
/// without decoding them, and lets the caller stop a scan it no longer needs.
/// A stopped scan returns nothing instead of a partial catalog.
pub fn scan(wanted: Option<&AtomicBool>) -> Vec<Game> {
    let mut games = Vec::new();
    if let Some(root) = env::var_os("LOCALAPPDATA") {
        epic(
            &PathBuf::from(root).join("com.epicgames.eglv2"),
            &mut games,
            wanted,
        );
    }
    // Steam can be installed on any drive.
    let root = crate::startup::read(
        windows_sys::core::w!(r"Software\Valve\Steam"),
        windows_sys::core::w!("SteamPath"),
    )
    .ok()
    .flatten()
    .map(PathBuf::from)
    .filter(|p| p.is_dir())
    .or_else(|| Some(PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Steam")));
    if let Some(root) = root {
        steam(&root, &mut games, wanted);
    }
    if let Some(root) = env::var_os("ProgramData") {
        let metadata = PathBuf::from(root).join("Riot Games/Metadata");
        riot(&metadata, &mut games, wanted);
    }
    add_recognized(recognized_by_windows(), &mut games);
    if cancelled(wanted) {
        return Vec::new();
    }
    games.sort_by_key(|game| game.name.to_lowercase());
    games
}

#[test]
fn latest_installation_wins_and_removal_is_respected() {
    let items = installations(
        r#"{"entries":4}
{"installationId":"a","complete":true}
{"installationId":"b","complete":false}
{"installationId":"b","complete":true}
{"installationId":"a","deleted":true}
invalid"#,
    );
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["installationId"], "b");
}
#[test]
fn steam_fields_preserve_names() {
    assert_eq!(
        fields("\t\"name\"\t\t\"KovaaK's\"\n{").next(),
        Some(("name", "KovaaK's"))
    );
}
#[cfg(test)]
fn test_dir(name: &str) -> PathBuf {
    let dir = env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("catalog-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}
#[cfg(test)]
fn image() -> Pixels {
    Pixels::from_rgba(1, 1, vec![255; 4])
}
#[test]
fn scans_locate_artwork_without_decoding_and_stop_when_cancelled() {
    let root = test_dir("scan");
    let base = root.join("steamapps/common/Outpost");
    let cache = root.join("appcache/librarycache/42");
    fs::create_dir_all(&base).unwrap();
    fs::create_dir_all(&cache).unwrap();
    fs::write(base.join("Outpost.exe"), b"").unwrap();
    fs::write(
        root.join("steamapps/appmanifest_42.acf"),
        "\"appid\" \"42\"\n\"name\" \"Outpost\"\n\"installdir\" \"Outpost\"",
    )
    .unwrap();
    // These are not images. A scan that decoded them would drop them.
    for name in ["library_hero.jpg", "library_600x900.jpg"] {
        fs::write(cache.join(name), b"x").unwrap();
    }
    let find = |wanted: Option<&AtomicBool>| {
        let mut games = Vec::new();
        steam(&root, &mut games, wanted);
        games
    };
    let paths = find(None);
    assert_eq!(paths.len(), 1);
    assert!(paths[0].sources.is_empty());
    let games = find(Some(&AtomicBool::new(true)));
    assert_eq!(
        games[0].sources,
        ["library_hero.jpg", "library_600x900.jpg"].map(|f| cache.join(f))
    );
    assert!(games[0].art.is_none());
    let stopped = AtomicBool::new(false);
    assert!(find(Some(&stopped)).is_empty());
    assert!(scan(Some(&stopped)).is_empty());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn riot_products_are_found_on_any_drive() {
    let root = test_dir("riot");
    let base = root.join("games/VALORANT/live");
    let exe = base.join("ShooterGame/Binaries/Win64/VALORANT-Win64-Shipping.exe");
    let meta = root.join("metadata/valorant.live");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::create_dir_all(&meta).unwrap();
    fs::create_dir_all(root.join("metadata/league_of_legends.live")).unwrap();
    let install = base.display().to_string().replace('\\', "/");
    fs::write(
        meta.join("valorant.live.product_settings.yaml"),
        format!("locale_data:\n    default_locale: \"en_US\"\nproduct_install_full_path: \"{install}\"\nproduct_install_root: \"C:/\"\n"),
    )
    .unwrap();
    let find = || {
        let mut games = Vec::new();
        riot(&root.join("metadata"), &mut games, None);
        games
    };
    assert!(find().is_empty(), "an uninstalled game stays hidden");
    fs::write(&exe, b"").unwrap();
    let mut games = find();
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].name, "VALORANT");
    assert!(windows::same_path(&games[0].path, &exe));

    // Windows may know the same game, a missing one and a browser.
    let (extra, browser) = (root.join("Extra.exe"), root.join("Chrome.exe"));
    fs::write(&extra, b"").unwrap();
    fs::write(&browser, b"").unwrap();
    let known = vec![exe, extra.clone(), browser, root.join("gone.exe")];
    add_recognized(known, &mut games);
    assert_eq!(games.len(), 2);
    assert_eq!(games[1].path, extra);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn full_screen_games_are_told_apart_from_apps() {
    for (path, game) in [
        (
            r"D:\Riot\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe",
            true,
        ),
        (
            r"D:\Lib\steamapps\common\Counter-Strike Global Offensive\game\bin\win64\cs2.exe",
            true,
        ),
        (r"C:\XboxGames\Forza\Content\forza.exe", true),
        (
            r"C:\Steam\steamapps\common\wallpaper_engine\wallpaper64.exe",
            false,
        ),
        (r"C:\Steam\steamapps\common\loose.exe", false),
        (
            r"C:\Steam\steamapps\common\OBS Studioin4bit\obs64.exe",
            false,
        ),
        (
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            false,
        ),
        (
            r"C:\Riot Games\Riot Client\RiotClientElectron\Riot Client.exe",
            false,
        ),
    ] {
        assert_eq!(is_game(Path::new(path)), game, "{path}");
    }
}
#[test]
#[ignore = "prints the games installed on this PC"]
fn installed_games() {
    let start = std::time::Instant::now();
    let games = scan(None);
    eprintln!("scan {:?}", start.elapsed());
    for g in games {
        eprintln!("{} | {} | {}", g.name, g.store, g.path.display());
    }
}
#[test]
fn artwork_decodes_visible_covers_once_and_skips_hidden_ones() {
    let dir = test_dir("art");
    let file = |name: &str| {
        let path = dir.join(name);
        fs::write(&path, b"x").unwrap();
        path
    };
    let (bad, good, other) = (file("bad"), file("good"), file("other"));
    let (a, b) = (Path::new("a.exe"), Path::new("b.exe"));
    let decoded = std::cell::RefCell::new(Vec::new());
    let decode = |p: &Path| {
        decoded.borrow_mut().push(p.to_owned());
        (p != bad).then(image)
    };
    let mut art = Artwork::default();
    assert!(art.worker().is_none());
    art.show(a, &[dir.join("missing"), bad.clone(), good.clone()]);
    art.show(a, &[bad.clone(), good.clone()]);
    art.show(b, std::slice::from_ref(&other));
    art.hide(b);
    assert_eq!(art.queue.lock().unwrap().pending.len(), 1);
    let worker = art.worker().unwrap();
    assert!(art.worker().is_none(), "one decoder at a time");
    let mut loaded = Vec::new();
    worker.run(decode, |l| loaded.push(l));
    assert_eq!(*decoded.borrow(), [bad.clone(), good.clone()]);
    assert!(loaded.len() == 1 && loaded[0].game == a && loaded[0].art.is_some());

    // Scrolling back uses the recent image, and the old result goes stale.
    let id = loaded[0].art.as_ref().unwrap().id();
    art.show(a, std::slice::from_ref(&good));
    assert!(!loaded[0].wanted());
    art.worker().unwrap().run(decode, |l| loaded.push(l));
    assert_eq!(decoded.borrow().len(), 2);
    assert_eq!(loaded[1].art.as_ref().unwrap().id(), id);

    // Leaving during a decode discards the result.
    art.show(b, std::slice::from_ref(&other));
    let worker = art.worker().unwrap();
    let art = std::cell::RefCell::new(art);
    worker.run(
        |_| {
            art.borrow_mut().clear();
            Some(image())
        },
        |_| panic!("delivered hidden artwork"),
    );
    assert!(!loaded[1].wanted());
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn recent_artwork_is_bounded() {
    let dir = test_dir("bound");
    let mut art = Artwork::default();
    for i in 0..40 {
        let file = dir.join(i.to_string());
        fs::write(&file, b"x").unwrap();
        let game = PathBuf::from(format!("{i}.exe"));
        art.show(&game, std::slice::from_ref(&file));
        art.worker().unwrap().run(|_| Some(image()), |_| {});
        art.hide(&game);
    }
    assert!(art.visible().is_empty());
    let mut queue = art.queue.lock().unwrap();
    let kept = (0..40)
        .filter(|i| {
            let key = FileKey::read(&dir.join(i.to_string())).unwrap();
            queue.recent.get(&key).is_some()
        })
        .count();
    assert_eq!(kept, 16);
    drop(queue);
    fs::remove_dir_all(dir).unwrap();
}
