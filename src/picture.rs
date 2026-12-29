use crate::ui::{Model, display, txt};
use rune::{Color, El, el, hex, row};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

const WHITE: &str = "#f5f5f5";
const MUTED: &str = "#919191";
const DIM: &str = "#545454";
fn paint(value: &str) -> Color {
    hex(value).unwrap()
}

fn rect(x: f32, y: f32, w: f32, h: f32, radius: f32, color: &str) -> El {
    el().size(w, h)
        .absolute(x, y)
        .radius(radius)
        .fill(paint(color))
}

pub(crate) fn monitor(desktop: bool, live: Option<&rune::Pixels>) -> El {
    let mut game = rect(31., 28., 394., 222., 6., "#252525");
    if !desktop && let Some(px) = live {
        game = game.pixels_fit(px, rune::SurfaceFit::Fit);
    }
    let mut chat = rect(441., 28., 152., 222., 6., "#070707")
        .border(1., paint("#505050"))
        .child(rect(1., 1., 150., 19., 5., "#191919"))
        .child(txt("# ranked", 12., DIM).absolute(8., 3.));
    for i in 0..4 {
        let y = 31. + i as f32 * 37.;
        chat = chat
            .child(rect(8., y, 14., 14., 7., "#191919"))
            .child(rect(
                26.,
                y + 2.,
                if i % 2 == 0 { 31. } else { 45. },
                4.,
                2.,
                "#343434",
            ))
            .child(rect(26., y + 10., 98. - 12. * i as f32, 4., 2., "#111111"));
    }
    chat = chat.child(rect(8., 196., 136., 18., 5., "#111111"));
    let mut panel = rect(0., 77., 624., 360., 16., "#111111")
        .child(rect(10., 10., 604., 340., 8., "#000000"))
        .child(game)
        .child(chat.opacity(if desktop { 1. } else { 0.4 }))
        .child(
            rect(441., 263., 152., 50., 6., "#080808")
                .border(1., paint("#222222"))
                .child(rect(8., 17., 16., 16., 8., "#191919"))
                .child(txt("Ana", 12., if desktop { MUTED } else { "#444444" }).absolute(30., 6.))
                .child(
                    txt(
                        "you up for ranked?",
                        12.,
                        if desktop { WHITE } else { "#282828" },
                    )
                    .absolute(30., 26.),
                ),
        )
        .child(rect(10., 324., 604., 1., 0., "#202020"))
        .child(
            txt(
                &crate::library::local_time(std::time::SystemTime::now()).1,
                12.,
                "#282828",
            )
            .absolute(579., 330.),
        );
    for i in 0..7 {
        panel = panel.child(rect(
            242. + 21. * i as f32,
            330.,
            14.,
            13.,
            5.,
            if i == 3 { "#202020" } else { "#080808" },
        ));
    }
    if desktop {
        panel
            .child(
                el().size(604., 340.)
                    .absolute(10., 10.)
                    .radius(8.)
                    .border(2., paint(WHITE)),
            )
            .child(txt("All of it in clips", 12., WHITE).absolute(31., 258.))
    } else {
        panel
            .child(
                el().size(394., 222.)
                    .absolute(31., 28.)
                    .radius(6.)
                    .border(2., paint(WHITE)),
            )
            .child(txt("In clips", 12., WHITE).absolute(31., 258.))
            .child(txt("Not in clips", 12., MUTED).absolute(487., 195.))
    }
}

fn source(desktop: bool, selected: bool) -> El {
    let name = if desktop { "Full desktop" } else { "Game only" };
    row()
        .key(if desktop {
            "desktop-source"
        } else {
            "game-source"
        })
        .role("radio")
        .label(name)
        .checked(selected)
        .focusable(true)
        .h(50.)
        .center_y()
        .on_press(move |m: &mut Model| {
            if m.draft.desktop != desktop {
                m.draft.desktop = desktop;
                if desktop {
                    m.draft.auto = false;
                }
                m.changed();
            }
        })
        .child(display(name, 43.5, if selected { WHITE } else { DIM }))
}

fn resolution(height: u32) -> El {
    // The primary display provides a size estimate before a game window exists.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let (w, h) = if w > 0 && h > 0 {
        (w as u32, h as u32)
    } else {
        (1920, 1080)
    };
    let out = if height == 0 { h } else { height.min(h) };
    let width = ((w * out + h) / (2 * h)) * 2;
    let mut diagram = rect(0., 535., 480., 270., 0., "#141414");
    let mut outline = None;
    for cap in [0, 2160, 1440, 1080, 900, 720] {
        if cap >= h {
            continue;
        }
        let pixels = if cap == 0 { h } else { cap };
        let chosen = out == pixels;
        let label = if cap == 0 {
            format!("Native · {h}p")
        } else {
            format!("{pixels}p")
        };
        let scale = pixels as f32 / h as f32;
        if chosen {
            outline = Some(scale);
        }
        diagram = diagram.child(
            row()
                .size(480. * scale, 270. * scale)
                .absolute(0., 270. * (1. - scale))
                .border(1., paint("#282828"))
                .on_press(move |m: &mut Model| {
                    m.draft.height = cap;
                    m.changed();
                })
                .child(el().grow(1.))
                .child(txt(&label, 12., if chosen { WHITE } else { DIM }))
                .px(9.)
                .py(8.),
        );
    }
    if let Some(scale) = outline {
        diagram = diagram.child(
            el().size(480. * scale, 270. * scale)
                .absolute(0., 270. * (1. - scale))
                .border(2., paint(WHITE)),
        );
    }
    let caption = if height == 0 {
        format!("{h}p · native")
    } else {
        format!("{height}p · maximum")
    };
    el().size(920., 805.)
        .absolute(0., 0.)
        .child(txt("Resolution", 14., MUTED).absolute(0., 501.))
        .child(diagram)
        .child(
            row()
                .absolute(544., 586.)
                .gap(16.)
                .center_y()
                .child(display(&width.to_string(), 44., WHITE))
                .child(txt("×", 28., MUTED))
                .child(display(&out.to_string(), 44., WHITE)),
        )
        .child(txt(&caption, 14., MUTED).absolute(544., 659.))
}

pub fn pane(s: &Model) -> El {
    let desktop = s.draft.desktop;
    let mut content = el()
        .size(920., 805.)
        .child(resolution(s.draft.height))
        .child(
            row()
                .absolute(0., 0.)
                .gap(50.)
                .center_y()
                .child(source(false, !desktop))
                .child(source(true, desktop)),
        )
        .child(
            monitor(desktop, s.live.as_ref())
                .key("capture-monitor")
                .on_visible(|m: &mut Model, visible, _| {
                    m.capture_visible = visible;
                }),
        );
    if desktop {
        content = content.child(
            txt(
                "Records everything visible on your primary display.",
                14.,
                MUTED,
            )
            .absolute(0., 450.),
        );
    }
    content
}
