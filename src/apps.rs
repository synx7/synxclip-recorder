//! Apps offered in the audio exclusion picker. They are listed only while it is
//! open. The recorder itself needs nothing but the chosen executable names.
use crate::{catalog, windows};
use std::path::{Path, PathBuf};
use synxclip::settings::Settings;

#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub exe: String,
    pub name: String,
    pub playing: bool,
    /// Listed first, in the order of `COMMON`.
    pub common: bool,
}

/// The first `ALWAYS` are offered even when they are not on this PC yet.
const ALWAYS: usize = 3;
const COMMON: [(&str, &str); 18] = [
    ("Spotify.exe", "Spotify"),
    ("Sonora.exe", "Sonora"),
    ("Liner.exe", "Liner"),
    ("Discord.exe", "Discord"),
    ("chrome.exe", "Google Chrome"),
    ("msedge.exe", "Microsoft Edge"),
    ("firefox.exe", "Firefox"),
    ("brave.exe", "Brave"),
    ("opera.exe", "Opera"),
    ("vivaldi.exe", "Vivaldi"),
    ("AppleMusic.exe", "Apple Music"),
    ("TIDAL.exe", "TIDAL"),
    ("Deezer.exe", "Deezer"),
    ("YouTube Music.exe", "YouTube Music"),
    ("vlc.exe", "VLC"),
    ("TeamSpeak.exe", "TeamSpeak"),
    ("ms-teams.exe", "Microsoft Teams"),
    ("Telegram.exe", "Telegram"),
];
fn rank(exe: &str) -> Option<usize> {
    COMMON
        .iter()
        .position(|(common, _)| common.eq_ignore_ascii_case(exe))
}

impl App {
    pub fn new(path: &Path, playing: bool) -> Self {
        let exe = path.file_name().unwrap_or_default().to_string_lossy();
        let common = rank(&exe);
        let name = match common {
            Some(i) => COMMON[i].1.into(),
            // Windows returns the file name when there is no product name.
            None => windows::app_name(path)
                .filter(|name| !name.eq_ignore_ascii_case(&exe))
                .unwrap_or_else(|| {
                    path.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into()
                }),
        };
        Self {
            exe: exe.into(),
            name,
            playing,
            common: common.is_some(),
        }
    }
}

/// Windows stores a volume level for each app that has played sound. The path
/// follows the last '|' and uses a device name instead of a drive letter.
fn history() -> Vec<PathBuf> {
    crate::startup::read_children(
        windows_sys::core::w!(
            r"Software\Microsoft\Internet Explorer\LowRegistry\Audio\PolicyConfig\PropertyStore"
        ),
        windows_sys::core::w!(""),
    )
    .iter()
    .filter_map(|entry| windows::drive_path(device_path(entry)?))
    .filter(|path| path.is_file())
    .collect()
}
fn device_path(entry: &str) -> Option<&str> {
    let (path, _) = entry.rsplit_once('|')?.1.split_once("%b")?;
    path.starts_with(r"\Device\").then_some(path)
}

/// Apps that are open or have played sound. Games and Windows itself are left
/// out.
pub fn scan(games: &[PathBuf]) -> Vec<App> {
    let open = windows::choices().into_iter().map(|path| (path, false));
    let old = history().into_iter().map(|path| (path, false));
    let mut found: Vec<App> = Vec::new();
    // Paths of running apps come first, because their names resolve best.
    for (path, playing) in windows::audio_apps().into_iter().chain(open).chain(old) {
        let system = path
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("Windows"));
        if system || catalog::is_game(&path) || games.iter().any(|g| windows::same_path(g, &path)) {
            continue;
        }
        let exe = path.file_name().unwrap_or_default().to_string_lossy();
        if !exe.to_ascii_lowercase().ends_with(".exe")
            || !Settings::can_exclude(&exe)
            || exe.eq_ignore_ascii_case("synxclip.exe")
        {
            continue;
        }
        match found
            .iter_mut()
            .find(|app| app.exe.to_lowercase() == exe.to_lowercase())
        {
            Some(app) => app.playing |= playing,
            None => found.push(App::new(&path, playing)),
        }
    }
    found
}
/// Completes and orders the list. An excluded app stays listed after it is
/// uninstalled, so it can be switched off.
pub fn with_excluded(mut apps: Vec<App>, cfg: &Settings) -> Vec<App> {
    let always = COMMON[..ALWAYS].iter().copied();
    let excluded = cfg.exclude_apps.iter().map(|a| (&*a.exe, &*a.name));
    for (exe, name) in always.chain(excluded) {
        if !apps
            .iter()
            .any(|app| app.exe.to_lowercase() == exe.to_lowercase())
        {
            apps.push(App {
                exe: exe.into(),
                name: name.into(),
                playing: false,
                common: rank(exe).is_some(),
            });
        }
    }
    apps.sort_by_cached_key(|app| {
        (
            rank(&app.exe).unwrap_or(usize::MAX),
            !app.playing,
            app.name.to_lowercase(),
        )
    });
    apps
}

#[test]
fn common_apps_lead_and_excluded_apps_stay_listed() {
    let app = |path: &str, playing| App::new(Path::new(path), playing);
    let mut cfg = Settings::default();
    cfg.exclude_app("Removed.exe", "Removed", true);
    cfg.exclude_app("SPOTIFY.EXE", "Spotify", true);
    let list = with_excluded(
        vec![
            app(r"C:\missing\Zed.exe", false),
            app(r"C:\missing\Radio.exe", true),
            app(r"C:\missing\Discord.exe", false),
        ],
        &cfg,
    );
    let names: Vec<_> = list.iter().map(|a| (&*a.name, a.common)).collect();
    assert_eq!(
        names,
        [
            ("Spotify", true),
            ("Sonora", true),
            ("Liner", true),
            ("Discord", true),
            ("Radio", false),
            ("Removed", false),
            ("Zed", false),
        ]
    );
    assert_eq!(with_excluded(list.clone(), &cfg), list);
}
#[test]
fn audio_history_paths_are_extracted() {
    let entry = r"{2}.\?\usb#vid|\Device\HarddiskVolume3\Apps\liner.exe%b{0000}";
    let path = r"\Device\HarddiskVolume3\Apps\liner.exe";
    assert_eq!(device_path(entry), Some(path));
    assert_eq!(device_path("{2}.|#%b{0000}"), None);
    assert_eq!(device_path(""), None);
    assert_eq!(windows::drive_path(r"\Device\Missing\a.exe"), None);
}
#[test]
#[ignore = "prints the apps on this PC"]
fn installed_apps() {
    let start = std::time::Instant::now();
    let found = scan(&Settings::load().games().cloned().collect::<Vec<_>>());
    eprintln!("scan {:?}", start.elapsed());
    for app in with_excluded(found, &Settings::load()) {
        eprintln!("{app:?}");
    }
}
