use crate::{
    engine::{Command, Demand, Status},
    library::{self, Library},
    picture, windows,
};
use rune::{AppHandle, Color, Cx, El, Family, ScrollSpec, TextStyle, Tx, col, el, hex, row, text};
use std::sync::mpsc::Sender;
use synxclip::settings::{self, Settings};
mod filmstrip;
mod setup;
pub use setup::Setup;
const WHITE: &str = "#f5f5f5";
const GREY: &str = "#909090";
const DIM: &str = "#565656";
const BG: &str = "#060606";
pub struct Model {
    pub setup: Option<Setup>,
    pub updater: Option<crate::updates::Control>,
    pub update_status: crate::updates::Status,
    pub tx: Sender<Command>,
    brand: rune::Pixels,
    pub draft: Settings,
    pub applied: Settings,
    pub status: Status,
    pub message: String,
    toast: Option<(String, std::time::Instant)>,
    pub library: Library,
    pub live: Option<rune::Pixels>,
    recent: filmstrip::Filmstrip,
    pub show_clip: bool,
    pub catalog: Vec<crate::catalog::Game>,
    catalog_request: u64,
    artwork: std::sync::Arc<crate::catalog::Artwork>,
    preview_demand: Demand,
    visible_covers: std::sync::Arc<std::collections::BTreeSet<std::path::PathBuf>>,
    pub capture_visible: bool,
    pub handle: Option<AppHandle<Model>>,
    page: usize,
    prefs: preferences::State,
    scroll_thumb: rune::Live<[f32; 2]>,
    number: String,
    before_drag: Option<Settings>,
    picker: Vec<std::path::PathBuf>,
}
impl Model {
    pub fn new(tx: Sender<Command>, cfg: Settings) -> Self {
        Self {
            setup: None,
            updater: None,
            update_status: Default::default(),
            tx,
            brand: rune::Pixels::from_rgba(
                224,
                56,
                include_bytes!("../assets/brand/title.rgba").to_vec(),
            ),
            applied: cfg.clone(),
            draft: cfg,
            status: Status::default(),
            message: String::new(),
            toast: None,
            library: Library::default(),
            live: None,
            recent: Default::default(),
            show_clip: false,
            catalog: vec![],
            catalog_request: 0,
            artwork: Default::default(),
            preview_demand: Default::default(),
            visible_covers: Default::default(),
            capture_visible: false,
            handle: None,
            page: if std::env::args().any(|a| a == "--settings") {
                2
            } else {
                0
            },
            prefs: Default::default(),
            scroll_thumb: rune::Live::new([0., 0.]),
            number: String::new(),
            before_drag: None,
            picker: Vec::new(),
        }
    }
    pub fn open_settings(&mut self, tx: &mut Tx) {
        self.library.pause();
        self.picker.clear();
        self.prefs.edit = None;
        self.page = 2;
        self.resume_settings(tx);
    }
    pub fn cancel_edit(&mut self) {
        self.prefs.edit = None;
        self.number.clear();
        self.before_drag = None;
    }
    pub fn toast(&mut self, text: String) {
        self.toast = Some((text, std::time::Instant::now()));
    }
    pub fn clear_catalog(&mut self) {
        self.catalog_request += 1;
        self.catalog.clear();
        self.artwork = Default::default();
        self.capture_visible = false;
        self.visible_covers = Default::default();
    }
    pub fn load_catalog(&mut self) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        self.catalog_request += 1;
        let id = self.catalog_request;
        let artwork = self.artwork.clone();
        std::thread::spawn(move || {
            let games = crate::catalog::scan(Some(&artwork));
            handle.update(move |m, _| {
                if m.catalog_request == id && m.handle.as_ref().is_some_and(|h| h.is_visible()) {
                    // Merge into both copies without committing unrelated draft edits.
                    let start = !m.applied.auto;
                    let added = m.applied.include_detected(games.iter().map(|g| &g.path));
                    m.draft.include_detected(games.iter().map(|g| &g.path));
                    m.catalog = games;
                    if added {
                        m.update_preview();
                        if m.busy() {
                            let _ = m.tx.send(Command::Apply(m.applied.clone()));
                        } else if start && m.applied.auto {
                            let _ = m.tx.send(Command::Arm(m.applied.clone()));
                        }
                    }
                }
            });
        });
    }
    fn demand(&self) -> Demand {
        let timeline = self.page == 0 && !self.library.viewing();
        let covers = (self.page == 1).then(|| self.visible_covers.clone());
        let preview = !self.applied.desktop
            && match self.page {
                0 => timeline && (!self.show_clip || !self.library.populated()),
                1 => !self.visible_covers.is_empty(),
                _ => self.capture_visible && !self.draft.desktop,
            };
        Demand {
            preview,
            timeline,
            covers,
        }
    }
    pub fn can_return_to_live(&self) -> bool {
        self.show_clip
            && (self.live.is_some()
                || !self.status.target.as_os_str().is_empty()
                || self.applied.preview_allowed())
    }
    pub fn set_preview_demand(&mut self, wanted: Demand) {
        if wanted != self.preview_demand {
            self.preview_demand = wanted.clone();
            let _ = self.tx.send(Command::Demand(wanted));
        }
    }
    pub fn update_preview(&self) {
        let cfg = &self.applied;
        let _ = self
            .tx
            .send(Command::Preview(cfg.preview_allowed().then(|| cfg.clone())));
    }
    pub fn clear_previews(&mut self) {
        self.live = None;
        self.recent.clear();
        self.show_clip = false;
    }
    pub fn preview(&mut self, path: &std::path::Path, rgba: Vec<u8>) {
        if !self.demand().wants(path)
            || path != self.status.source()
            || !self
                .handle
                .as_ref()
                .is_some_and(|h| h.is_visible() && h.is_minimized() != Some(true))
        {
            return;
        }
        if self.status.active && self.page == 0 && !self.status.minimized {
            self.recent
                .sample(std::time::Instant::now(), self.applied.seconds, &rgba);
        }
        if let Some(live) = &self.live {
            live.set(640, 360, rgba);
        } else {
            self.live = Some(rune::Pixels::from_rgba(640, 360, rgba));
        }
    }
    pub fn receive(&mut self, status: Status) {
        if status.active && !self.status.active && self.applied.audio & 1 != 0 {
            self.library.mute_for_capture();
        }
        if self.status.source() != status.source() || self.status.active != status.active {
            // Suspending an idle preview must not switch away from a selected clip.
            self.live = None;
            self.recent.clear();
        }
        self.status = status;
    }
    pub fn reload(&mut self) {
        if let Some(h) = self.handle.clone() {
            self.library.refresh(h, self.applied.directory());
        }
    }
    fn busy(&self) -> bool {
        self.status.active || self.status.waiting
    }
    pub fn changed(&mut self) {
        if self.draft.desktop {
            self.draft.auto = false;
            self.draft.on_launch = false;
        }
        if self.status.active && !self.draft.compatible(&self.applied) {
            self.message = "Stop replay to apply these changes. Save your clip first.".into();
            return;
        }
        match self.draft.save() {
            Ok(()) => {
                let gains_changed = self.applied.gains != self.draft.gains;
                self.commit(self.draft.clone());
                self.message.clear();
                if gains_changed {
                    let _ = self.tx.send(Command::Gains(self.applied.gains));
                }
                if self.busy() {
                    let _ = self.tx.send(Command::Apply(self.applied.clone()));
                }
            }
            Err(e) => self.message = e.to_string(),
        }
    }
    fn commit(&mut self, saved: Settings) {
        let old = std::mem::replace(&mut self.applied, saved);
        if old.game != self.applied.game
            || old.other_games != self.applied.other_games
            || old.desktop != self.applied.desktop
            || old.hide_idle_preview != self.applied.hide_idle_preview
            || old.hide_game_border != self.applied.hide_game_border
        {
            self.update_preview();
        }
        if old.seconds != self.applied.seconds {
            self.recent.clear();
        }
        if old.keys != self.applied.keys {
            let _ = self.tx.send(Command::Bind(self.applied.keys));
        }
        if old.folder != self.applied.folder {
            self.reload();
            self.inspect_preferences();
        }
    }
    pub fn shortcut_toggle(&mut self) {
        if self.prefs.edit.is_none() {
            if self.draft.desktop && !self.busy() {
                self.message = "Start full desktop replay from the status button.".into();
                return;
            }
            self.toggle();
        }
    }
    fn toggle(&mut self) {
        if self.busy() {
            let _ = self.tx.send(Command::Stop);
            if self.applied != self.draft {
                match self.draft.save() {
                    Ok(()) => {
                        self.commit(self.draft.clone());
                        self.message.clear()
                    }
                    Err(e) => self.message = e.to_string(),
                }
            }
        } else if !self.draft.desktop && self.draft.game.as_os_str().is_empty() {
            self.library.pause();
            self.page = 1;
            self.picker = if self.draft.games().next().is_none() {
                windows::choices()
            } else {
                vec![]
            };
        } else {
            self.changed();
            if self.draft == self.applied {
                let _ = self.tx.send(Command::Arm(self.applied.clone()));
            }
        }
    }
    fn save_clip(&mut self) {
        let _ = self.tx.send(Command::Save);
    }
}
fn c(s: &str) -> Color {
    hex(s).unwrap()
}
pub fn txt(s: &str, size: f32, ink: &str) -> El {
    text(s.to_owned())
        .font(TextStyle::new(size, 400.).family(Family::Named("Archivo")))
        .color(c(ink))
}
pub fn display(s: &str, size: f32, ink: &str) -> El {
    text(s.to_owned())
        .font(TextStyle::new(size, 500.).family(Family::Named("Archivo Expanded")))
        .color(c(ink))
}
fn press(key: &str, label: &str, f: impl Fn(&mut Model, &mut Tx) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .focusable(true)
        .center_y()
        .on_press(f)
}
fn link(
    key: &str,
    s: &str,
    active: bool,
    size: f32,
    f: impl Fn(&mut Model, &mut Tx) + 'static,
) -> El {
    press(key, s, f)
        .h(38.)
        .child(txt(s, size, if active { WHITE } else { GREY }))
}
fn top(s: &Model, w: f32) -> El {
    let mut bar = row()
        .absolute(0., 0.)
        .size(w, 46.)
        .window_drag()
        .center_y()
        .child(el().w(20.))
        .child(
            el().w(140.).h(46.).child(
                el().absolute(0., 9.)
                    .size(112., 28.)
                    .pixels_fit(&s.brand, rune::SurfaceFit::Fit)
                    .role("img")
                    .label("synxclip"),
            ),
        );
    if s.setup.is_none() {
        for (i, (name, width)) in [("Moments", 83.), ("Games", 70.), ("Settings", 82.)]
            .into_iter()
            .enumerate()
        {
            bar = bar.child(
                link(name, name, i == s.page, 14., move |s, tx| {
                    s.prefs.edit = None;
                    if i != s.page {
                        if s.page == 0 {
                            s.library.pause();
                        }
                        s.page = i;
                        if i == 1 {
                            s.load_catalog();
                        }
                        if i == 2 {
                            s.resume_settings(tx);
                        }
                    }
                    s.picker.clear();
                    if i == 0 && !s.library.populated() {
                        s.reload();
                    }
                })
                .pt(3.)
                .w(width),
            );
        }
        let status = if s.status.active {
            if s.applied.desktop {
                "Recording desktop"
            } else {
                "Replay on"
            }
        } else if s.status.waiting {
            "Waiting for a game"
        } else {
            "Replay off"
        };
        bar = bar
            .child(el().grow(1.))
            .child(
                press("status", "Start or stop replay", |s, _| s.toggle())
                    .h(40.)
                    .gap(8.)
                    .child(el().size(6., 6.).radius(3.).fill(c(if s.status.active {
                        "#ff514b"
                    } else {
                        DIM
                    })))
                    .child(txt(status, 12., GREY)),
            )
            .child(el().w(20.));
    } else {
        bar = bar.child(el().grow(1.));
    }
    for (i, name) in ["Minimize", "Maximize", "Close"].into_iter().enumerate() {
        let shape = match i {
            0 => el().size(10., 1.).fill(c(GREY)),
            1 => el().size(10., 10.).radius(2.).border(1., c(GREY)),
            _ => el()
                .size(16., 16.)
                .child(
                    el().size(15., 1.)
                        .absolute(0., 7.)
                        .rotate(std::f32::consts::FRAC_PI_4)
                        .fill(c(GREY)),
                )
                .child(
                    el().size(15., 1.)
                        .absolute(0., 7.)
                        .rotate(-std::f32::consts::FRAC_PI_4)
                        .fill(c(GREY)),
                ),
        };
        bar = bar.child(
            press(name, name, move |s, tx| match i {
                0 => {
                    s.library.pause();
                    s.clear_previews();
                    tx.minimize()
                }
                1 => tx.toggle_maximized(),
                _ if s.setup.is_some() => tx.quit(),
                _ => match s.applied.close {
                    settings::Close::Taskbar => tx.minimize(),
                    settings::Close::Tray => tx.close_window(),
                    settings::Close::Quit => tx.quit(),
                },
            })
            .size(46., 46.)
            .center()
            .hover(c(if i == 2 { "#9c2428" } else { "#202020" }))
            .child(shape),
        );
    }
    bar
}
pub fn timeline(s: &Model, w: f32) -> El {
    let length = s.applied.seconds;
    let track = w - 80.;
    let elapsed = if s.status.active {
        s.status.seconds.floor().min(length as f64) as u32
    } else {
        length
    };
    // With a live feed the strip itself shows history. A second moving edge
    // would jump backward every time the encoder evicts a whole keyframe group.
    let progress = if s.live.is_some() {
        0.
    } else {
        (s.status.seconds / length as f64).clamp(0., 1.) as f32
    };
    let note = if s.status.active {
        format!("Save up to {length} seconds")
    } else if s.status.waiting {
        "Replay starts when a game opens".into()
    } else {
        "Replay is off".into()
    };
    let film = s.recent.view(track, length);
    col()
        .absolute(40., 390.)
        .size(track, 75.)
        .child(
            row()
                .h(23.)
                .center_y()
                .justify_between()
                .child(txt(
                    &format!("−{}:{:02}", elapsed / 60, elapsed % 60),
                    12.,
                    DIM,
                ))
                .child(txt("Now", 12., if s.status.active { WHITE } else { DIM })),
        )
        .child(
            press("replay", &note, |s, _| {
                if s.status.active {
                    s.show_clip = false;
                    s.save_clip()
                } else if !s.busy() {
                    s.toggle()
                }
            })
            .w_full()
            .h(48.)
            .center_y()
            .child(
                el().absolute(0., 4.)
                    .size(track, 40.)
                    .fill(c("#010101"))
                    .radius(7.),
            )
            .child(
                el().absolute(track * (1. - progress), 4.)
                    .size(progress * track, 40.)
                    .fill(c("#252525"))
                    .radius(6.),
            )
            .child(film)
            .child(el().w(16.))
            .child(if s.status.active && s.live.is_some() {
                el()
            } else {
                txt(&note, 12., if s.status.active { WHITE } else { DIM })
            })
            .child(
                el().absolute(track - 2., 0.)
                    .size(2., 48.)
                    .fill(c(if s.status.active { "#ff4136" } else { DIM })),
            ),
        )
}
fn moments(s: &Model, w: f32, h: f32) -> El {
    if s.library.populated() {
        return library::moments(s, w, h);
    }
    let info = if !s.status.active && !s.status.waiting {
        if s.status.preview_error {
            "Preview unavailable. Check that the selected game is visible.".into()
        } else if s.live.is_some() {
            "Live preview only. Start replay to save moments.".into()
        } else {
            "Open Games to choose a game, or start replay to wait for it.".into()
        }
    } else if !s.status.key.is_empty() {
        format!(
            "Press {} in a game to save up to {} seconds",
            s.status.key, s.applied.seconds
        )
    } else {
        "Use the replay bar or tray menu to save a clip".into()
    };
    col()
        .size(w, h)
        .fill(c(BG))
        .child(el().size(w, 465.).linear_gradient(
            std::f32::consts::PI,
            [(0., c("#010101")), (0.43, c("#060606")), (1., c("#010101"))],
        ))
        .child(live_image(s, w))
        .child(txt(&info, 14., GREY).absolute(40., 498.))
        .child(timeline(s, w))
}
pub fn live_image(s: &Model, w: f32) -> El {
    let source = s.status.source();
    if source.as_os_str().is_empty() {
        return el().absolute(0., 0.);
    }
    let mut hero = el().size(w, 466.).absolute(0., 0.).fill(Color::BLACK);
    let art = s
        .catalog
        .iter()
        .find(|g| windows::same_path(&g.path, source))
        .and_then(|g| g.art.as_ref());
    if let Some(px) = s.live.as_ref().or(art) {
        hero = hero.pixels_fit(px, rune::SurfaceFit::Fill);
    }
    let active = s.status.active;
    let length = s.applied.seconds;
    let title = Settings::game_name(source);
    let info = if s.status.minimized {
        "Game minimized".into()
    } else if s.live.is_none() {
        "Waiting for game preview".into()
    } else if active && s.status.height > 0 {
        format!(
            "Replay  \u{b7}  buffered {}:{:02}  \u{b7}  {}p {}",
            s.status.seconds as u32 / 60,
            s.status.seconds as u32 % 60,
            s.status.height,
            s.applied.fps
        )
    } else if active {
        "Starting replay".into()
    } else {
        "Live preview  \u{b7}  Replay off".into()
    };
    let label = if active {
        format!("Save up to {length} seconds")
    } else {
        "Start replay".into()
    };
    let hint = if active {
        &s.status.key
    } else {
        &s.status.toggle_key
    };
    hero.child(el().absolute(0., 0.).size(w, 466.).linear_gradient(
        std::f32::consts::PI,
        [
            (0., Color::BLACK.alpha(0.94)),
            (0.40, Color::BLACK.alpha(0.06)),
            (0.58, Color::BLACK.alpha(0.35)),
            (1., Color::BLACK),
        ],
    ))
    .child(
        display(&title, 70., WHITE)
            .w(w - 460.)
            .truncate()
            .absolute(40., 283.),
    )
    .child(txt(&info, 14., GREY).absolute(40., 366.))
    .child(
        row()
            .absolute(w - 430., 329.)
            .size(390., 56.)
            .center_y()
            .gap(20.)
            .child(el().grow(1.))
            .child(txt(hint, 12., GREY))
            .child(
                library::button("live-action", &label, 210., true, |m| {
                    if m.status.active {
                        m.save_clip()
                    } else if !m.busy() {
                        m.toggle()
                    }
                })
                .press_scale(0.97)
                .press_motion(filmstrip::PRESS, filmstrip::PRESS),
            ),
    )
}
fn switch(key: &str, on: bool, f: impl Fn(&mut Model) + 'static) -> El {
    let name = if on { "Records" } else { "Won't record" };
    press(key, name, move |s, _| f(s))
        .gap(16.)
        .h(46.)
        .child(
            el().size(36., 20.)
                .radius(10.)
                .fill(c(if on { WHITE } else { "#383838" }))
                .child(
                    el().size(16., 16.)
                        .radius(8.)
                        .absolute(if on { 18. } else { 2. }, 2.)
                        .fill(c(if on { "#030303" } else { GREY })),
                ),
        )
        .child(txt(name, 18., if on { WHITE } else { GREY }))
}
fn picker(s: &Model) -> El {
    let mut area = col().gap(10.).child(
        row()
            .center_y()
            .gap(20.)
            .child(link(
                "choose",
                "Add a game synxclip missed",
                true,
                14.,
                |s, _| {
                    if !s.picker.is_empty() {
                        s.picker.clear();
                        return;
                    }
                    s.picker = windows::choices()
                        .into_iter()
                        .filter(|p| {
                            !s.draft.games().any(|g| windows::same_path(g, p))
                                && !s.catalog.iter().any(|g| windows::same_path(&g.path, p))
                        })
                        .collect();
                    if s.picker.is_empty() {
                        s.toast("Open the game to select its window.".into());
                    }
                },
            ))
            .child(txt("Pick it from the apps running now", 14., GREY)),
    );
    for (i, p) in s.picker.iter().enumerate() {
        let path = p.clone();
        let title = p.file_name().unwrap_or_default().to_string_lossy();
        area = area.child(link(
            &format!("pick{i}"),
            &title,
            false,
            17.,
            move |s, _| {
                s.picker.clear();
                if s.applied.desktop && s.busy() {
                    s.message = "Stop desktop replay before switching to a game.".into();
                    return;
                }
                s.draft.desktop = false;
                s.draft.set_game(path.clone(), true);
                s.draft.auto = !s.draft.manual_start && !s.draft.on_launch;
                if !s.busy() && !s.applied.auto && s.draft.auto {
                    s.toggle()
                } else {
                    s.changed()
                }
            },
        ));
    }
    area
}
fn games(s: &Model, w: f32, h: f32) -> El {
    let mut list = col()
        .absolute(40., 81.)
        .size(w - 80., h - 85.)
        .scroll(ScrollSpec::default())
        .gap(22.)
        .child(
            col()
                .h(110.)
                .gap(6.)
                .child(display("Games", 44., WHITE))
                .child(txt(
                    "synxclip records a game's window while one of these is open.",
                    18.,
                    GREY,
                )),
        )
        .child(txt("Your games", 14., GREY));
    if s.draft.games().next().is_none() && s.catalog.is_empty() {
        list = list.child(display("No games found yet", 26., WHITE));
    }
    let discovered = s
        .catalog
        .iter()
        .filter(|g| !s.draft.games().any(|p| windows::same_path(p, &g.path)))
        .map(|g| &g.path);
    for (idx, path) in s.draft.games().chain(discovered).enumerate() {
        let entry = s.catalog.iter().find(|g| windows::same_path(path, &g.path));
        let name = Settings::game_name(path);
        let title = entry.map_or(name.as_str(), |g| &g.name);
        let (info, thumbnail) = s.library.game_summary(&name);
        let art = entry.and_then(|g| g.art.as_ref());
        let mut cover = el().size(160., 90.).radius(8.).fill(c("#101010")).center();
        let active = windows::same_path(path, s.status.source());
        let live = s.live.as_ref().filter(|_| active);
        if art.is_none() {
            let game = path.clone();
            let clip = thumbnail.map(|c| (c.index, c.generation));
            cover = cover
                .key(format!("cover-{}-{clip:?}", path.display()))
                .on_visible(move |s: &mut Model, on, _| {
                    let visible = std::sync::Arc::make_mut(&mut s.visible_covers);
                    if on {
                        visible.insert(game.clone());
                    } else {
                        visible.remove(&game);
                    }
                    if let Some((i, g)) = clip {
                        s.library.cover_visible(i, g, on);
                    }
                });
        }
        if let Some(px) = art
            .or(live)
            .or_else(|| thumbnail.and_then(|cover| cover.image))
        {
            cover = cover
                .clip_rounded(8.)
                .pixels_fit(px, rune::SurfaceFit::Fill);
        } else {
            cover = cover.child(display(&name.chars().take(1).collect::<String>(), 34., DIM));
        }
        // The per-game rule is independent of the global replay status.
        let on = s
            .applied
            .enabled_games()
            .any(|p| windows::same_path(p, path));
        let path = path.clone();
        let mut details = vec![];
        if thumbnail.is_some() || active || entry.is_none() {
            details.push(if thumbnail.is_some() {
                info.as_str()
            } else {
                "No moments"
            });
        }
        if active {
            details.push(if s.status.minimized {
                "minimized"
            } else {
                "playing now"
            });
        }
        if let Some(g) = entry {
            details.push(g.store);
        }
        let info = details.join("  \u{b7}  ");
        let text_width = (w - 440.).clamp(240., 470.);
        list = list.child(
            row()
                .h(90.)
                .gap(24.)
                .center_y()
                .child(cover)
                .child(
                    col()
                        .w(text_width)
                        .gap(8.)
                        .child(display(title, 28., WHITE).w(text_width).truncate())
                        .child(txt(&info, 14., GREY).w(text_width).truncate()),
                )
                .child(switch(&format!("game-{idx}"), on, move |s| {
                    if s.applied.desktop && s.busy() {
                        s.message = "Stop desktop replay before switching to a game.".into();
                        return;
                    }
                    let recording = windows::same_path(&s.status.target, &path);
                    s.draft.desktop = false;
                    s.draft.set_game(path.clone(), !on);
                    s.draft.auto =
                        s.draft.game.is_absolute() && !s.draft.manual_start && !s.draft.on_launch;
                    if recording {
                        let _ = s.tx.send(Command::Stop);
                        if let Err(e) = s.draft.save() {
                            s.message = e.to_string();
                            return;
                        }
                        s.commit(s.draft.clone());
                        if s.applied.auto {
                            let _ = s.tx.send(Command::Arm(s.applied.clone()));
                        }
                    } else if !s.busy() && !on && !s.applied.auto && s.draft.auto {
                        s.toggle()
                    } else {
                        s.changed()
                    }
                })),
        );
    }
    list = list.child(picker(s).pt(6.)).child(el().h(6.)).child(
        col()
            .gap(12.)
            .child(txt("Never record", 14., GREY))
            .child(txt(
                "synxclip ignores these apps, even when they are full screen.",
                14.,
                GREY,
            )),
    );
    if s.draft.disabled_games.is_empty() {
        list = list.child(txt("None yet. Detected games record by default.", 14., DIM));
    }
    for p in &s.draft.disabled_games {
        list = list.child(txt(&Settings::game_name(p), 14., GREY));
    }
    list.child(el().h(22.))
}
#[path = "preferences.rs"]
mod preferences;
pub fn on_key(s: &mut Model, e: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if s.setup.is_some() {
        return setup::key(s, e, tx);
    }
    if s.page == 0 && library::key(s, &e.key) {
        return true;
    }
    preferences::on_key(s, e, tx)
}
pub fn poll(s: &mut Model, _: f64, tx: &mut Tx) -> bool {
    if s.setup.is_some() {
        return false;
    }
    if s.library.deferred()
        && s.handle
            .as_ref()
            .is_some_and(|h| h.is_visible() && h.is_minimized() != Some(true))
    {
        s.reload();
    }
    s.set_preview_demand(s.demand());
    if s.page == 0
        && (s.show_clip || s.live.is_none())
        && !s.library.viewing()
        && s.handle
            .as_ref()
            .is_some_and(|h| h.is_visible() && h.is_minimized() != Some(true))
    {
        s.library.ensure_poster();
    }
    let mut changed = s.status.active
        && !s.status.minimized
        && s.preview_demand.timeline
        && s.preview_demand.preview
        && s.handle
            .as_ref()
            .is_some_and(|h| h.is_visible() && h.is_minimized() != Some(true))
        && s.recent.tick(tx);
    if let Some((_, start)) = &s.toast {
        let left = std::time::Duration::from_secs(3).saturating_sub(start.elapsed());
        if left.is_zero() {
            s.toast = None;
            changed = true;
        } else {
            tx.wake_after(left);
        }
    }
    (s.page == 0 && s.library.tick(tx)) || changed
}
pub fn view(s: &Model, cx: &mut Cx<Model>) -> El {
    s.recent.reduce_motion.set(cx.is_reduced_motion());
    let (w, h) = cx.window_size();
    if let Some(setup) = &s.setup {
        return setup::view(s, setup, w, h).child(top(s, w));
    }
    let mut root = el()
        .w_full()
        .h_full()
        .fill(c(BG))
        .child(match s.page {
            1 => games(s, w, h),
            2 => preferences::view(s, w, h),
            _ => moments(s, w, h),
        })
        .child(top(s, w));
    let msg = if !s.message.is_empty() {
        &s.message
    } else if !s.status.active && !s.status.note.is_empty() {
        &s.status.note
    } else if s.status.result.starts_with("Save failed") || s.status.saving {
        &s.status.result
    } else if !s.status.audio_warning.is_empty() {
        &s.status.audio_warning
    } else if let Some((text, _)) = &s.toast {
        text
    } else {
        ""
    };
    if !msg.is_empty() {
        root = root.child(
            press("notice", "Dismiss", |s, _| {
                s.message.clear();
                s.toast = None;
                s.status.note.clear();
                s.status.result.clear()
            })
            .absolute(
                40.,
                if s.library.viewing() && s.page == 0 {
                    56.
                } else {
                    h - 60.
                },
            )
            .px(18.)
            .h(40.)
            .radius(20.)
            .fill(c("#202020"))
            .child(txt(msg, 14., WHITE)),
        );
    }
    root
}

#[test]
fn recording_can_resume_live_view_even_when_idle_previews_are_off() {
    let (tx, _) = std::sync::mpsc::channel();
    let mut m = Model::new(tx, Settings::default());
    m.applied.hide_idle_preview = true;
    m.show_clip = true;
    assert!(!m.can_return_to_live());
    m.receive(Status {
        active: true,
        target: r"C:\Test\Game.exe".into(),
        ..Default::default()
    });
    assert!(m.live.is_none() && m.can_return_to_live());
    m.show_clip = false;
    assert!(m.demand().preview && !m.can_return_to_live());
}

#[test]
fn preview_demand_follows_visible_surfaces() {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut m = Model::new(tx, Settings::default());
    let game = std::path::PathBuf::from(r"C:\Test\X.exe");
    assert!(m.demand().wants(&game) && m.demand().timeline);
    m.page = 1;
    assert!(!m.demand().wants(&game));
    std::sync::Arc::make_mut(&mut m.visible_covers).insert(game.clone());
    m.set_preview_demand(m.demand());
    m.set_preview_demand(m.demand());
    assert!(matches!(rx.try_recv(),Ok(Command::Demand(d)) if d.wants(&game) && !d.timeline));
    assert!(rx.try_recv().is_err());
    assert!(!m.demand().wants(std::path::Path::new(r"C:\Test\Y.exe")));
    m.page = 2;
    assert!(!m.demand().wants(&game));
    m.capture_visible = true;
    assert!(m.demand().wants(&game));
    m.draft.desktop = true;
    assert!(!m.demand().wants(&game));
    m.applied.desktop = true;
    m.page = 0;
    assert!(!m.demand().wants(&game) && m.demand().timeline);
}

#[test]
fn changing_preview_sources_or_starting_replay_discards_old_frames() {
    let (tx, _) = std::sync::mpsc::channel();
    let mut model = Model::new(tx, Settings::default());
    let path = std::path::PathBuf::from(r"C:\Games\Game.exe");
    let idle = Status {
        preview_target: path.clone(),
        ..Default::default()
    };
    model.receive(idle.clone());
    model.live = Some(rune::Pixels::from_rgba(1, 1, vec![255; 4]));
    model.receive(idle);
    assert!(model.live.is_some());
    model.receive(Status {
        active: true,
        target: path,
        ..Default::default()
    });
    assert!(model.live.is_none());
    model.live = Some(rune::Pixels::from_rgba(1, 1, vec![255; 4]));
    model.receive(Status::default());
    assert!(model.live.is_none());
}
