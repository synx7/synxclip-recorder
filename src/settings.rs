use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::{env, fs, io};

fn local() -> PathBuf {
    PathBuf::from(env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA"))
}
pub fn root() -> PathBuf {
    local().join("synxclip")
}
fn library_path(videos: PathBuf) -> PathBuf {
    // Existing libraries stay in place, including the Originals subfolder.
    let old = videos.join("ClipRune");
    if old.is_dir() {
        old
    } else {
        videos.join("synxclip")
    }
}
pub fn clips() -> PathBuf {
    library_path(PathBuf::from(env::var_os("USERPROFILE").expect("USERPROFILE")).join("Videos"))
}

/// Backup and antivirus programs can hold a file for a moment.
fn read_when_free(path: &std::path::Path) -> io::Result<Vec<u8>> {
    let mut result = fs::read(path);
    for _ in 0..10 {
        if !matches!(&result, Err(e) if e.kind() != io::ErrorKind::NotFound) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        result = fs::read(path);
    }
    result
}

#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Close {
    Taskbar,
    #[default]
    Tray,
    Quit,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Shortcut {
    pub mods: u32,
    pub vk: u32,
}
impl Shortcut {
    pub fn single(self) -> bool {
        self.mods == 0
    }
    // Ordinary keys must reach the game. Only the save action can use them
    // without modifiers, and they must never go through RegisterHotKey.
    pub fn passthrough(self) -> bool {
        self.single() && !(112..=135).contains(&self.vk)
    }
    pub fn valid(self) -> bool {
        if self.passthrough() {
            return matches!(self.vk, 8 | 9 | 13 | 19 | 20 | 32..=40 | 44..=46
                | 48..=57 | 65..=90 | 93 | 96..=111 | 144 | 145 | 186..=192 | 219..=223 | 226);
        }
        self.mods <= 7
            && ((112..=135).contains(&self.vk)
                || (self.mods & 3 != 0
                    && ((48..=57).contains(&self.vk) || (65..=90).contains(&self.vk))))
    }
    pub fn label(self) -> String {
        let mut keys = String::new();
        for (flag, name) in [(2, "Ctrl "), (4, "Shift "), (1, "Alt ")] {
            if self.mods & flag != 0 {
                keys.push_str(name);
            }
        }
        let name = match self.vk {
            8 => "Backspace",
            9 => "Tab",
            13 => "Enter",
            19 => "Pause",
            20 => "CapsLock",
            32 => "Space",
            33 => "PgUp",
            34 => "PgDn",
            35 => "End",
            36 => "Home",
            37 => "Left",
            38 => "Up",
            39 => "Right",
            40 => "Down",
            44 => "PrtSc",
            45 => "Insert",
            46 => "Delete",
            93 => "Menu",
            96..=105 => return format!("Num{}", self.vk - 96),
            106 => "Num*",
            107 => "Num+",
            108 => "Num,",
            109 => "Num-",
            110 => "Num.",
            111 => "Num/",
            112..=135 => return format!("{keys}F{}", self.vk - 111),
            144 => "NumLock",
            145 => "ScrollLock",
            186..=192 | 219..=223 | 226 => {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                    MAPVK_VK_TO_CHAR, MapVirtualKeyW,
                };
                let ch = unsafe { MapVirtualKeyW(self.vk, MAPVK_VK_TO_CHAR) } & 0xffff;
                return match char::from_u32(ch) {
                    Some('=') => "=/+".into(),
                    Some(c) if !c.is_control() => c.to_string(),
                    _ => format!("VK{}", self.vk),
                };
            }
            _ => {
                keys.push(char::from_u32(self.vk).unwrap_or('?'));
                return keys;
            }
        };
        keys.push_str(name);
        keys
    }
}
fn shortcuts() -> [Shortcut; 2] {
    [Shortcut { mods: 1, vk: 121 }, Shortcut { mods: 1, vk: 120 }]
}

/// An app whose sound stays out of clips. Its executable name identifies it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExcludedApp {
    pub exe: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub desktop: bool,
    pub game: PathBuf,
    #[serde(default)]
    pub other_games: Vec<PathBuf>,
    #[serde(default)]
    pub disabled_games: Vec<PathBuf>,
    pub seconds: u32,
    pub fps: i32,
    pub kbps: i32,
    pub speed: i32,
    pub audio: i32,
    pub startup_tray: bool,
    #[serde(default)]
    pub disable_updates: bool,
    pub auto: bool,
    // Unlike an empty game list, a deliberate global opt-out survives discovery.
    #[serde(default)]
    pub manual_start: bool,
    #[serde(default)]
    pub hide_idle_preview: bool,
    #[serde(default = "default_hide_game_border")]
    pub hide_game_border: bool,
    #[serde(default)]
    pub gains: [i32; 2],
    #[serde(default)]
    pub exclude_apps: Vec<ExcludedApp>,
    #[serde(default)]
    pub separate_audio: bool,
    #[serde(default)]
    pub folder: Option<PathBuf>,
    #[serde(default)]
    pub close: Close,
    #[serde(default)]
    pub sound: bool,
    #[serde(default)]
    pub notify: bool,
    #[serde(default)]
    pub recycle: bool,
    #[serde(default)]
    pub on_launch: bool,
    #[serde(default = "shortcuts")]
    pub keys: [Shortcut; 2],
    // keys[0] stays authoritative for existing profiles and the Windows listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternate_save_key: Option<Shortcut>,
}

const MAX_EXCLUDED: usize = 64;
/// Bitrate of each AAC track.
const AUDIO_KBPS: usize = 160;

fn default_hide_game_border() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            desktop: false,
            height: 0,
            game: PathBuf::new(),
            other_games: vec![],
            disabled_games: vec![],
            seconds: 30,
            fps: 60,
            kbps: 7465,
            speed: -1,
            audio: 1,
            startup_tray: false,
            disable_updates: false,
            auto: false,
            manual_start: false,
            hide_idle_preview: false,
            hide_game_border: true,
            gains: [0; 2],
            exclude_apps: vec![],
            separate_audio: false,
            folder: None,
            close: Close::Tray,
            sound: false,
            notify: false,
            recycle: false,
            on_launch: false,
            keys: shortcuts(),
            alternate_save_key: None,
        }
    }
}

pub fn same_game(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b
        || a.components()
            .map(|c| c.as_os_str())
            .zip(b.components().map(|c| c.as_os_str()))
            .all(|(x, y)| x.eq_ignore_ascii_case(y))
            && a.components().count() == b.components().count()
}

impl Settings {
    /// A muted input must not keep an open capture stream.
    pub fn audio_inputs(&self) -> i32 {
        self.audio & (i32::from(self.gains[0] > -60) | (i32::from(self.gains[1] > -60) << 1))
    }

    /// Two tracks need two open inputs. A single input always records one track.
    pub fn separate_tracks(&self) -> bool {
        self.separate_audio && self.audio_inputs() == 3
    }

    pub fn select_save_mode(&mut self, single: bool) {
        if self.keys[0].single() == single {
            return;
        }
        let mods = if single { 0 } else { 1 };
        let mut next = self
            .alternate_save_key
            .filter(|k| k.single() == single && k.valid() && *k != self.keys[1])
            .unwrap_or(Shortcut { mods, vk: 121 });
        if next == self.keys[1] {
            next.vk = 119; // F8 when the replay toggle already owns F10.
        }
        self.alternate_save_key = Some(std::mem::replace(&mut self.keys[0], next));
    }

    pub fn directory(&self) -> PathBuf {
        self.folder.clone().unwrap_or_else(clips)
    }
    pub fn expected_bytes(&self) -> usize {
        let audio = if self.separate_tracks() {
            2 * AUDIO_KBPS
        } else if self.audio_inputs() != 0 {
            AUDIO_KBPS
        } else {
            0
        };
        (self.kbps as usize + audio) * 125 * self.seconds as usize
    }
    pub fn estimated_seconds(&self) -> u32 {
        let per_second = self.expected_bytes() / self.seconds.max(1) as usize;
        self.seconds.min((self.cap() / per_second.max(1)) as u32)
    }
    // Only video format and switching between desktop/game need a restart.
    // All other edits, including disabling a microphone, must reach the engine.
    pub fn while_recording(&self, active: &Self) -> Self {
        let mut next = self.clone();
        next.fps = active.fps;
        next.kbps = active.kbps;
        next.speed = active.speed;
        next.height = active.height;
        next.desktop = active.desktop;
        if next.desktop {
            next.auto = false;
            next.on_launch = false;
        }
        next
    }
    pub fn load() -> Self {
        // The previous recorder profile is read-only. All subsequent changes go
        // to the new profile. Never fall back on a parse or permissions error.
        let profile = root().join("settings.json");
        let bytes = read_when_free(&profile).or_else(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                fs::read(local().join("ClipRune/settings.json"))
            } else {
                Err(e)
            }
        });
        let found = !matches!(&bytes, Err(e) if e.kind() == io::ErrorKind::NotFound);
        if let Ok(bytes) = &bytes
            && let Some(s) = Self::parse(bytes)
        {
            return s;
        }
        if found {
            // The next change replaces the profile. Keep a copy of this one.
            let _ = fs::copy(&profile, profile.with_file_name("settings.unreadable.json"));
            if let Ok(backup) = fs::read(profile.with_file_name("settings.json.bak"))
                && let Some(mut s) = Self::parse(&backup)
            {
                // The backup may predate the user's last microphone mute.
                s.audio &= !2;
                return s;
            }
            return Self {
                manual_start: true,
                ..Self::default()
            };
        }
        let mut s = Self::default();
        // The previous profile can suggest a game. Only detected installs
        // or games chosen here are eligible for automatic replay.
        let old = env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("Clip/settings.json");
        if let Ok(bytes) = fs::read(old)
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(game) = v["games"]["seen"]
                .as_array()
                .and_then(|list| list.iter().find(|g| g["record"] == true))
            && let Some(path) = game["exe_path"].as_str()
        {
            // A legacy suggestion is visible in Games, but is never a
            // capture or preview target until explicitly enabled.
            s.set_game(PathBuf::from(path), false);
        }
        s
    }
    fn parse(bytes: &[u8]) -> Option<Self> {
        let profile: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let mut s = Self::deserialize(&profile).ok()?;
        // v0.1.16 had one switch for each of these apps.
        for (old, name) in [("exclude_spotify", "Spotify"), ("exclude_sonora", "Sonora")] {
            if profile[old] == true {
                s.exclude_app(&format!("{name}.exe"), name, true);
            }
        }
        // Drop a damaged entry instead of rejecting the whole profile.
        s.exclude_apps.retain(|app| Self::can_exclude(&app.exe));
        s.exclude_apps.truncate(MAX_EXCLUDED);
        s.valid().then_some(s)
    }
    /// Windows Explorer is the parent of most apps, so excluding it would
    /// silence nearly everything.
    pub fn can_exclude(exe: &str) -> bool {
        !exe.is_empty()
            && !exe.contains(['\0', '\\', '/'])
            && !exe.eq_ignore_ascii_case("explorer.exe")
    }
    pub fn excludes(&self, exe: &str) -> bool {
        self.exclude_apps
            .iter()
            .any(|app| app.exe.to_lowercase() == exe.to_lowercase())
    }
    /// False when the app cannot be added.
    pub fn exclude_app(&mut self, exe: &str, name: &str, on: bool) -> bool {
        if !on {
            self.exclude_apps
                .retain(|app| app.exe.to_lowercase() != exe.to_lowercase());
        } else if !self.excludes(exe) {
            if !Self::can_exclude(exe) || self.exclude_apps.len() == MAX_EXCLUDED {
                return false;
            }
            self.exclude_apps.push(ExcludedApp {
                exe: exe.into(),
                name: name.into(),
            });
        }
        true
    }
    fn valid(&self) -> bool {
        (5..=300).contains(&self.seconds)
            && self
                .other_games
                .iter()
                .chain(&self.disabled_games)
                .all(|p| p.is_absolute())
            && (1..=240).contains(&self.fps)
            && (100..=500000).contains(&self.kbps)
            && [-1, 0, 25, 33].contains(&self.speed)
            && (0..=3).contains(&self.audio)
            && (self.height == 0
                || ((144..=4320).contains(&self.height) && self.height.is_multiple_of(2)))
            && self.gains.iter().all(|v| (-60..=6).contains(v))
            && self.folder.as_ref().is_none_or(|f| f.is_absolute())
            && self.keys.iter().all(|k| k.valid())
            && !self.keys[1].passthrough()
            && self.keys[0] != self.keys[1]
            && (!(self.auto || self.on_launch) || (self.game.is_absolute() && !self.desktop))
    }
    pub fn save(&self) -> io::Result<()> {
        if !self.valid() {
            return Err(io::Error::other("Select a game first"));
        }
        fs::create_dir_all(root())?;
        let destination = root().join("settings.json");
        let backup = root().join("settings.json.bak");
        let tmp = root().join(format!(
            "settings-{}-{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let result = (|| {
            let bytes = serde_json::to_vec_pretty(self)?;
            let mut file = fs::File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            if destination.is_file() {
                let _ = fs::copy(&destination, &backup);
            }
            fs::rename(&tmp, &destination)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
    pub fn cap(&self) -> usize {
        // Allow peak VBR bursts and an extra keyframe interval, with a hard ceiling.
        let audio = AUDIO_KBPS * (1 + usize::from(self.separate_tracks()));
        ((self.kbps as usize + audio) * 125 * (self.seconds as usize + 3) * 3 / 2)
            .clamp(16 << 20, 384 << 20)
    }
    pub fn include_detected<'a>(&mut self, paths: impl IntoIterator<Item = &'a PathBuf>) -> bool {
        let mut changed = false;
        for path in paths {
            if !path.is_absolute() || self.disabled_games.iter().any(|g| same_game(g, path)) {
                continue;
            }
            if !self.records(path) {
                changed = true;
                if !self.follow_update(path) {
                    self.set_game(path.clone(), true);
                } else if !self.records(path) {
                    continue;
                }
            }
            if !self.auto && !self.manual_start && !self.desktop && !self.on_launch {
                self.auto = true;
                changed = true;
            }
        }
        changed
    }
    /// Roblox runs each version from a new folder in Versions. Keep the user's
    /// choice, and one entry once the old version is gone.
    fn follow_update(&mut self, path: &std::path::Path) -> bool {
        let base = |p: &std::path::Path| p.ancestors().nth(2).map(PathBuf::from);
        let Some(folder) = base(path).filter(|f| {
            f.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("Versions"))
        }) else {
            return false;
        };
        let older = |old: &PathBuf| {
            old.file_name()
                .zip(path.file_name())
                .is_some_and(|(old, new)| old.eq_ignore_ascii_case(new))
                && base(old).is_some_and(|old| same_game(&old, &folder))
        };
        if let Some(old) = std::iter::once(&mut self.game)
            .chain(&mut self.other_games)
            .chain(&mut self.disabled_games)
            .find(|old| older(old) && !old.exists())
        {
            *old = path.into();
            return true;
        }
        let disabled = self.disabled_games.iter().any(older);
        if disabled {
            self.disabled_games.push(path.into());
        }
        disabled
    }
    pub fn preview_allowed(&self) -> bool {
        !self.hide_idle_preview && !self.desktop && self.game.is_absolute()
    }
    pub fn enabled_games(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.game)
            .chain(&self.other_games)
            .filter(|p| p.is_absolute() && !self.disabled_games.iter().any(|d| same_game(d, p)))
    }
    /// Whether `path` may be captured. Checks each list once.
    pub fn records(&self, path: &std::path::Path) -> bool {
        !self.disabled_games.iter().any(|d| same_game(d, path))
            && std::iter::once(&self.game)
                .chain(&self.other_games)
                .any(|p| p.is_absolute() && same_game(p, path))
    }
    /// Case-insensitive identity with the same rules as `same_game`.
    pub fn game_key(path: &std::path::Path) -> std::ffi::OsString {
        let mut key = std::ffi::OsString::with_capacity(path.as_os_str().len() + 1);
        for part in path.components() {
            key.push(part.as_os_str().to_ascii_lowercase());
            key.push("\0");
        }
        key
    }
    pub fn games(&self) -> impl Iterator<Item = &PathBuf> {
        self.enabled_games().chain(&self.disabled_games)
    }
    pub fn set_game(&mut self, path: PathBuf, enabled: bool) {
        if !path.is_absolute() {
            return;
        }
        self.disabled_games.retain(|p| !same_game(p, &path));
        self.other_games.retain(|p| !same_game(p, &path));
        if enabled {
            if self.game.as_os_str().is_empty() {
                self.game = path;
            } else if !same_game(&self.game, &path) {
                self.other_games.push(path);
            }
        } else {
            if same_game(&self.game, &path) {
                self.game = if self.other_games.is_empty() {
                    PathBuf::new()
                } else {
                    self.other_games.remove(0)
                };
            }
            self.disabled_games.push(path);
            if self.game.as_os_str().is_empty() {
                self.auto = false;
                self.on_launch = false;
            }
        }
    }
    pub fn name(&self) -> String {
        if self.desktop {
            return "Desktop".into();
        }
        Self::game_name(&self.game)
    }
    pub fn game_name(game: &std::path::Path) -> String {
        let name = game.file_stem().unwrap_or_default().to_string_lossy();
        if name.eq_ignore_ascii_case("FortniteClient-Win64-Shipping") {
            return "Fortnite".into();
        }
        if name.eq_ignore_ascii_case("RocketLeague") {
            return "Rocket League".into();
        }
        if name.eq_ignore_ascii_case("FPSAimTrainer-Win64-Shipping") {
            return "KovaaK's".into();
        }
        if name.eq_ignore_ascii_case("RobloxPlayerBeta") {
            return "Roblox".into();
        }
        if name.eq_ignore_ascii_case("cs2") {
            return "Counter-Strike 2".into();
        }
        // Released Unreal Engine games end in "-<platform>-Shipping".
        let mut parts = name.rsplitn(3, '-');
        let name = match (parts.next(), parts.next(), parts.next()) {
            (Some(end), _, Some(title)) if end.eq_ignore_ascii_case("shipping") => title,
            _ => &name,
        };
        let name: String = name
            .chars()
            .filter(|ch| ch.is_alphanumeric() || " _-".contains(*ch))
            .take(40)
            .collect();
        if name.trim().is_empty() {
            "Game".into()
        } else {
            name
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn save_modes_keep_existing_shortcuts_and_remember_both_after_reload() {
        let mut s = Settings::default();
        assert_eq!(s.keys.map(Shortcut::label), ["Alt F10", "Alt F9"]);
        for existing in [Shortcut { mods: 0, vk: 117 }, Shortcut { mods: 2, vk: 75 }] {
            s.keys[0] = existing;
            s.alternate_save_key = None;
            let old = serde_json::to_string(&s).unwrap();
            assert!(!old.contains("alternate_save_key"));
            s = serde_json::from_str(&old).unwrap();
            s.select_save_mode(existing.single());
            assert_eq!(s.keys[0], existing);
            s.select_save_mode(!existing.single());
            assert_eq!(
                s.keys[0].label(),
                if existing.single() { "Alt F10" } else { "F10" }
            );
            let other = Shortcut {
                mods: u32::from(existing.single()),
                vk: 119,
            };
            s.keys[0] = other;
            s = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
            s.select_save_mode(existing.single());
            assert_eq!(s.keys[0], existing);
            s.select_save_mode(!existing.single());
            assert_eq!(s.keys[0], other);
            assert_eq!(s.keys[1].label(), "Alt F9");
            assert!(s.valid());
        }
    }
    #[test]
    fn save_mode_skips_invalid_or_conflicting_alternates() {
        let mut s = Settings::default();
        s.keys[1] = Shortcut { mods: 0, vk: 121 };
        s.select_save_mode(true);
        assert_eq!(s.keys[0].label(), "F8");
        s.keys[1] = shortcuts()[0];
        s.select_save_mode(false);
        assert_eq!(s.keys[0].label(), "Alt F8");
        s.alternate_save_key = Some(Shortcut { mods: 0, vk: 0 });
        s.select_save_mode(true);
        assert_eq!(s.keys[0].label(), "F10");
        assert!(s.valid());
    }
    #[test]
    fn rebrand_preserves_existing_library() {
        let dir = env::temp_dir().join(format!("synxclip-library-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        assert_eq!(library_path(dir.clone()), dir.join("synxclip"));
        let previous = dir.join("ClipRune");
        fs::create_dir(&previous).unwrap();
        assert_eq!(library_path(dir.clone()), previous);
        fs::remove_dir(previous).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn pending_video_does_not_defer_audio_storage_or_exclusions() {
        let mut live = Settings {
            audio: 3,
            recycle: true,
            ..Default::default()
        };
        live.set_game(PathBuf::from(r"C:\Game.exe"), true);
        let mut draft = live.clone();
        draft.fps = 120;
        draft.height = 1440;
        draft.gains[1] = -60;
        draft.audio = 1;
        draft.recycle = false;
        draft.exclude_app("Spotify.exe", "Spotify", true);
        draft.separate_audio = true;
        draft.folder = Some(PathBuf::from(r"C:\Clips"));
        draft.set_game(live.game.clone(), false);
        let next = draft.while_recording(&live);
        assert_eq!((next.fps, next.height), (60, 0));
        assert_eq!((next.audio, next.gains[1]), (1, -60));
        assert!(!next.recycle && next.folder == draft.folder);
        assert!(next.excludes("spotify.exe") && next.separate_audio);
        assert!(next.enabled_games().next().is_none());
    }
    #[test]
    fn legacy_suggestion_stays_excluded_after_discovery() {
        let mut s = Settings::default();
        let old = PathBuf::from(r"C:\old.exe");
        let new = PathBuf::from(r"C:\new.exe");
        s.set_game(old.clone(), false);
        assert!(!s.preview_allowed());
        s.include_detected([&new, &old]);
        assert!(s.auto);
        assert_eq!(s.enabled_games().collect::<Vec<_>>(), [&new]);
    }
    #[test]
    fn replay_estimate_accounts_for_ceiling() {
        let mut s = Settings::default();
        assert_eq!(s.estimated_seconds(), 30);
        s.seconds = 300;
        s.kbps = 37325;
        assert_eq!(s.estimated_seconds(), 85);
    }
    #[test]
    fn second_track_is_budgeted_only_when_both_inputs_record() {
        let mixed = Settings {
            audio: 3,
            ..Default::default()
        };
        let mut split = Settings {
            separate_audio: true,
            ..mixed.clone()
        };
        assert!(split.separate_tracks() && !mixed.separate_tracks());
        assert_eq!(
            split.expected_bytes() - mixed.expected_bytes(),
            160 * 125 * 30
        );
        assert_eq!(split.cap() - mixed.cap(), 160 * 125 * 33 * 3 / 2);
        for (audio, gains) in [(0, [0, 0]), (1, [0, 0]), (2, [0, 0]), (3, [0, -60])] {
            split.audio = audio;
            split.gains = gains;
            let single = Settings {
                separate_audio: false,
                ..split.clone()
            };
            assert!(!split.separate_tracks());
            assert_eq!(split.expected_bytes(), single.expected_bytes());
            assert_eq!(split.cap(), single.cap());
        }
        split.audio = 3;
        split.gains = [0; 2];
        split.seconds = 300;
        split.kbps = 37325;
        assert_eq!(split.cap(), 384 << 20);
    }
    #[test]
    fn game_rules_round_trip_without_enabling_disabled_games() {
        let mut s = Settings::default();
        let a = PathBuf::from(r"C:\games\one.exe");
        let b = PathBuf::from(r"C:\games\two.exe");
        s.set_game(a.clone(), true);
        s.set_game(b.clone(), true);
        s.auto = true;
        s.set_game(a.clone(), false);
        assert_eq!(s.enabled_games().collect::<Vec<_>>(), [&b]);
        assert!(s.auto);
        s.set_game(b.clone(), false);
        assert!(!s.auto && s.enabled_games().next().is_none());
        s.set_game(a.clone(), true);
        assert_eq!(s.games().collect::<Vec<_>>(), [&a, &b]);
        assert_eq!(
            s,
            serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap()
        );
    }
    #[test]
    fn discovered_games_default_on_and_respect_exclusions() {
        let games = [
            PathBuf::from(r"C:\Games\One.exe"),
            PathBuf::from(r"D:\Games\Two.exe"),
            PathBuf::from(r"C:\Games\Three.exe"),
        ];
        let mut cfg = Settings::default();
        assert!(cfg.include_detected(&games));
        assert!(cfg.valid() && cfg.auto);
        assert_eq!(cfg.enabled_games().count(), 3);
        assert!(cfg.disabled_games.is_empty());
        cfg.set_game(games[0].clone(), false);
        let mut saved: Settings =
            serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert!(!saved.include_detected(&games));
        assert!(!saved.include_detected([&PathBuf::from("c:/GAMES/ONE.exe")]));
        assert_eq!(saved.enabled_games().count(), 2);
        saved.set_game(games[1].clone(), false);
        saved.set_game(games[2].clone(), false);
        assert!(!saved.include_detected(&games));
        assert!(!saved.auto);
        let next = PathBuf::from(r"C:\Games\New.exe");
        assert!(saved.include_detected([&next]));
        assert!(saved.auto);
        assert_eq!(saved.enabled_games().collect::<Vec<_>>(), [&next]);
        assert_eq!(saved.disabled_games, games);
    }
    #[test]
    fn excluded_apps_replace_the_old_switches() {
        let mut old = serde_json::to_value(Settings::default()).unwrap();
        old["exclude_spotify"] = true.into();
        old["exclude_sonora"] = true.into();
        old["exclude_apps"] = serde_json::json!([
            {"exe": "SPOTIFY.exe", "name": "Spotify"},
            {"exe": "", "name": "Damaged"},
            {"exe": "Explorer.EXE", "name": "Windows Explorer"},
        ]);
        let mut s = Settings::parse(&serde_json::to_vec(&old).unwrap()).unwrap();
        let names = |s: &Settings| -> Vec<_> {
            s.exclude_apps.iter().map(|app| app.name.clone()).collect()
        };
        assert_eq!(names(&s), ["Spotify", "Sonora"]);
        assert_eq!(
            s,
            Settings::parse(&serde_json::to_vec(&s).unwrap()).unwrap()
        );
        assert!(!s.exclude_app("explorer.exe", "Windows Explorer", true));
        assert!(!s.exclude_app(r"C:\a.exe", "A", true));
        assert!(s.exclude_app("SONORA.EXE", "", false));
        assert_eq!(names(&s), ["Spotify"]);
        for i in 0..80 {
            assert_eq!(s.exclude_app(&format!("{i}.exe"), "App", true), i < 63);
        }
        assert!(s.exclude_app("Spotify.exe", "Spotify", true));
    }
    #[test]
    fn updated_games_keep_one_entry_and_their_rule() {
        let game = |version: &str| {
            PathBuf::from(format!(
                r"C:\missing\Versions\{version}\RobloxPlayerBeta.exe"
            ))
        };
        let mut cfg = Settings::default();
        assert!(cfg.include_detected([&game("one")]));
        assert!(cfg.include_detected([&game("two")]));
        assert_eq!(cfg.games().collect::<Vec<_>>(), [&game("two")]);
        cfg.set_game(game("two"), false);
        assert!(cfg.include_detected([&game("three")]));
        assert_eq!(cfg.disabled_games, [game("three")]);
        assert!(!cfg.records(&game("three")) && !cfg.auto);
        // The old version can still be there when the new one starts.
        let dir = env::temp_dir().join(format!("synxclip-versions-{}", std::process::id()));
        let kept = dir.join(r"Versions\one\RobloxPlayerBeta.exe");
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&kept, b"").unwrap();
        let mut both = Settings::default();
        both.set_game(kept.clone(), false);
        let new = dir.join(r"Versions\two\RobloxPlayerBeta.exe");
        both.include_detected([&new]);
        assert_eq!(both.disabled_games, [kept, new]);
        fs::remove_dir_all(dir).unwrap();
        // Different games can share a file name outside a Versions folder.
        let mut steam = Settings::default();
        steam.set_game(PathBuf::from(r"C:\missing\common\Portal\hl2.exe"), false);
        let other = PathBuf::from(r"C:\missing\common\Half-Life 2\hl2.exe");
        steam.include_detected([&other]);
        assert!(steam.records(&other));
        // Another program in a sibling folder is a separate game.
        let other = PathBuf::from(r"C:\missing\Versions\two\Other.exe");
        assert!(cfg.include_detected([&other]));
        assert_eq!(cfg.enabled_games().collect::<Vec<_>>(), [&other]);
    }
    #[test]
    fn game_names_drop_the_engine_suffix() {
        for (file, name) in [
            ("VALORANT-Win64-Shipping.exe", "VALORANT"),
            ("Marvel-WinGDK-shipping.exe", "Marvel"),
            ("FortniteClient-Win64-Shipping.exe", "Fortnite"),
            ("FPSAimTrainer-Win64-Shipping.exe", "KovaaK's"),
            ("RobloxPlayerBeta.exe", "Roblox"),
            ("-Win64-Shipping.exe", "Game"),
            ("Half-Life-2.exe", "Half-Life-2"),
        ] {
            assert_eq!(Settings::game_name(std::path::Path::new(file)), name);
        }
    }
    #[test]
    fn discovery_respects_global_capture_preferences() {
        for mut cfg in [
            Settings {
                desktop: true,
                ..Default::default()
            },
            Settings {
                manual_start: true,
                ..Default::default()
            },
            Settings {
                on_launch: true,
                game: PathBuf::from(r"C:\Games\One.exe"),
                ..Default::default()
            },
        ] {
            assert!(cfg.include_detected([&PathBuf::from(r"C:\Games\Two.exe")]));
            assert!(cfg.valid() && !cfg.auto);
            assert!(cfg.disabled_games.is_empty());
        }
    }
    #[test]
    fn previous_profile_keeps_custom_values() {
        let old = r#"{"height":0,"desktop":false,"game":"","seconds":30,"fps":60,"kbps":12000,"speed":33,"audio":1,"startup_tray":false,"auto":false}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert!(s.valid());
        assert!(s.exclude_apps.is_empty() && !s.separate_audio);
        assert!(
            s.hide_game_border,
            "profiles without the field should get the safe borderless default"
        );
        assert_eq!(
            s,
            Settings {
                kbps: 12000,
                speed: 33,
                ..Default::default()
            }
        );
    }

    #[test]
    fn border_setting_preserves_an_explicit_opt_out() {
        let mut s = Settings::default();
        assert!(s.hide_game_border);
        s.hide_game_border = false;
        let loaded: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert!(!loaded.hide_game_border);
    }
    #[test]
    fn extended_settings_roundtrip() {
        let mut s = Settings {
            seconds: 300,
            disable_updates: true,
            hide_game_border: true,
            gains: [-60, 6],
            exclude_apps: vec![ExcludedApp {
                exe: "Liner.exe".into(),
                name: "Liner".into(),
            }],
            separate_audio: true,
            fps: 240,
            height: 888,
            kbps: 37325,
            ..Default::default()
        };
        assert!(s.valid());
        assert_eq!(s.cap(), 384 << 20);
        assert!(s.expected_bytes() > s.cap());
        assert_eq!(
            s,
            serde_json::from_slice::<Settings>(&serde_json::to_vec(&s).unwrap()).unwrap()
        );
        s.gains[0] = 7;
        assert!(!s.valid());
        s.gains[0] = 0;
        s.keys[0] = s.keys[1];
        assert!(!s.valid());
    }
    #[test]
    fn corrupt_values_never_arm() {
        for s in [
            Settings {
                on_launch: true,
                desktop: true,
                ..Default::default()
            },
            Settings {
                auto: true,
                ..Default::default()
            },
            Settings {
                seconds: u32::MAX,
                ..Default::default()
            },
            Settings {
                audio: 7,
                ..Default::default()
            },
        ] {
            assert!(!s.valid())
        }
    }
    #[test]
    fn cap_covers_target_average() {
        for seconds in [15, 30, 60, 120] {
            for kbps in [7465, 12000, 16000, 22395] {
                let s = Settings {
                    seconds,
                    kbps,
                    ..Default::default()
                };
                assert!(
                    s.cap() >= (seconds as usize) * (kbps as usize + 160) * 125
                        && s.cap() <= 384 << 20
                );
            }
        }
    }
}

#[test]
fn preview_requires_a_selected_game_and_respects_opt_out() {
    let mut cfg = Settings::default();
    assert!(!cfg.preview_allowed());
    let game = PathBuf::from(r"C:\Games\Game.exe");
    cfg.set_game(game.clone(), true);
    assert!(cfg.preview_allowed());
    assert!(!cfg.auto);
    cfg.desktop = true;
    assert!(!cfg.preview_allowed());
    cfg.desktop = false;
    cfg.hide_idle_preview = true;
    assert!(!cfg.preview_allowed());
    cfg.hide_idle_preview = false;
    cfg.set_game(game, false);
    assert!(!cfg.preview_allowed());
}

#[test]
fn game_lookup_respects_disabled_paths_and_case() {
    let path = PathBuf::from(r"C:\Games\Test.exe");
    let other = PathBuf::from("c:/games/./TEST.exe");
    let mut cfg = Settings {
        game: path.clone(),
        ..Default::default()
    };
    assert!(same_game(&path, &other));
    assert_eq!(Settings::game_key(&path), Settings::game_key(&other));
    assert!(cfg.records(&other));
    cfg.disabled_games.push(other);
    assert!(!cfg.records(&path));
    assert!(!cfg.include_detected([&path]));
    assert_eq!(cfg.enabled_games().count(), 0);
}
