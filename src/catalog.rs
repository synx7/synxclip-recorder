//! Discover installed games. Startup only needs paths, including when started in the tray.
use crate::{
    cache::{Cache, FileKey},
    windows,
};

pub type Artwork = std::sync::Mutex<Cache<rune::Pixels, 48>>;
fn cover(cache: &Artwork, path: &Path) -> Option<rune::Pixels> {
    let key = FileKey::read(path)?;
    if let Some(px) = cache.lock().unwrap().get(&key) {
        return Some(px);
    }
    let px = windows::cover(path)?;
    cache.lock().unwrap().insert(key, px.clone());
    Some(px)
}
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

pub struct Game {
    pub path: PathBuf,
    pub name: String,
    pub store: &'static str,
    pub art: Option<rune::Pixels>,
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

fn epic(root: &Path, games: &mut Vec<Game>, artwork: Option<&Artwork>) {
    let Some(entries) = read(&root.join("installations.jsonl")) else {
        return;
    };
    let catalog: Value = read(&root.join("cache/prod/catalog-cache.json"))
        .and_then(|data| serde_json::from_str(&data).ok())
        .unwrap_or_default();
    for row in installations(&entries) {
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
        let art = artwork
            .is_some()
            .then(|| &item["keyImages"])
            .and_then(|v| v.as_array())
            .and_then(|keys| {
                ["DieselGameBox", "DieselGameBoxTall", "Featured"]
                    .iter()
                    .find_map(|kind| {
                        let key = keys.iter().find(|k| k["type"] == *kind)?["md5"].as_str()?;
                        if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return None;
                        }
                        let file = root.join("images").join(format!("{key}.jpg"));
                        file.is_file().then_some(file)
                    })
            })
            .into_iter()
            .chain(
                [
                    "FortniteGame/Content/Splash/Splash.bmp",
                    "TAGame/Splash/PCConsole/Splash.bmp",
                ]
                .map(|p| base.join(p)),
            )
            .find_map(|p| cover(artwork?, &p));
        let name = item["title"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| synxclip::settings::Settings::game_name(&path));
        games.push(Game {
            path,
            name,
            store: "Epic Games",
            art,
        });
    }
}
fn fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let mut parts = line.split('"');
        Some((parts.nth(1)?, parts.nth(1)?))
    })
}
fn steam(root: &Path, games: &mut Vec<Game>, artwork: Option<&Artwork>) {
    let folders = read(&root.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    let mut libraries = vec![root.to_owned()];
    for (_, value) in fields(&folders).filter(|(k, _)| *k == "path") {
        let path = PathBuf::from(value.replace("\\\\", "\\"));
        if path.is_absolute() && !libraries.iter().any(|p| windows::same_path(&path, p)) {
            libraries.push(path)
        }
    }
    for lib in libraries {
        let apps = lib.join("steamapps");
        let Ok(entries) = fs::read_dir(&apps) else {
            continue;
        };
        for entry in entries.flatten() {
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
            let cache = root.join("appcache/librarycache").join(id);
            let art = ["header.jpg", "library_hero.jpg", "library_600x900.jpg"]
                .iter()
                .find_map(|f| cover(artwork?, &cache.join(f)));
            games.push(Game {
                path,
                name: name.to_string(),
                store: "Steam",
                art,
            });
        }
    }
}
pub fn scan(artwork: Option<&Artwork>) -> Vec<Game> {
    let mut games = Vec::new();
    if let Some(root) = env::var_os("LOCALAPPDATA") {
        epic(
            &PathBuf::from(root).join("com.epicgames.eglv2"),
            &mut games,
            artwork,
        );
    }
    if let Some(root) = env::var_os("ProgramFiles(x86)") {
        steam(&PathBuf::from(root).join("Steam"), &mut games, artwork);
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
