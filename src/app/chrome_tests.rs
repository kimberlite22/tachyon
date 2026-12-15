//! The browser chrome and its menus drawn into software buffers. Set `TACHYON_SHOT_DIR`
//! to a folder to get the frames as PNGs.

use super::menu::{main_menu_entries, step, MainAction};
use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{LogicalPosition, PhysicalSize, Rgb8Pixel};

const WIDTH: f32 = 1280.0;
const HEIGHT: f32 = 720.0;
const FRAME: Duration = Duration::from_millis(16);

/// Every window gets a buffer of its own; the newest is last.
struct Headless {
    windows: Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>,
    now: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.windows.borrow_mut().push(window.clone());
        Ok(window)
    }

    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

struct Shot {
    width: usize,
    height: usize,
    pixels: Vec<Rgb8Pixel>,
}

impl Shot {
    fn at(&self, x: usize, y: usize) -> Rgb8Pixel {
        self.pixels[y * self.width + x]
    }

    fn save(&self, dir: Option<&Path>, name: &str) {
        let Some(dir) = dir else { return };
        let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("png file");
        let mut encoder = png::Encoder::new(
            std::io::BufWriter::new(file),
            self.width as u32,
            self.height as u32,
        );
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let bytes: Vec<u8> = self.pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        encoder
            .write_header()
            .and_then(|mut writer| writer.write_image_data(&bytes))
            .expect("png written");
    }
}

/// Draws the whole window at `scale`, `size` logical pixels.
fn draw(window: &MinimalSoftwareWindow, scale: f32, size: (f32, f32)) -> Shot {
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    let (width, height) = (
        (size.0 * scale).round() as usize,
        (size.1 * scale).round() as usize,
    );
    window.set_size(PhysicalSize::new(width as u32, height as u32));
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![Rgb8Pixel::default(); width * height];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width);
    });
    Shot {
        width,
        height,
        pixels,
    }
}

fn press(window: &MinimalSoftwareWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn key(window: &MinimalSoftwareWindow, text: impl Into<SharedString>) {
    let text = text.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

/// Where line `i` of the menu has its middle, from the top of the window.
fn middle_of(entries: &[MenuEntry], i: usize) -> f32 {
    let height = |e: &MenuEntry| if e.separator { 9.0 } else { 32.0 };
    6.0 + entries[..i].iter().map(height).sum::<f32>() + 16.0
}

fn setup() -> (Headless, Option<PathBuf>) {
    let windows = Rc::new(RefCell::new(Vec::new()));
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        windows: windows.clone(),
        now: now.clone(),
    }))
    .expect("one platform per test thread");
    let dump = std::env::var_os("TACHYON_SHOT_DIR").map(PathBuf::from);
    if let Some(dir) = &dump {
        std::fs::create_dir_all(dir).expect("the shot folder is made");
    }

    (Headless { windows, now }, dump)
}

#[test]
fn tab_landing_slot_and_tear_off() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    let tab = |title: &str, page| TabData {
        title: title.into(),
        page,
        ..Default::default()
    };
    let tabs = vec![
        TabData {
            pinned: true,
            ..tab("History", Page::History)
        },
        tab("New Tab", Page::NewTab),
        tab("Settings", Page::Settings),
        tab("Extensions", Page::Extensions),
    ];
    ui.set_tabs(ModelRc::new(VecModel::from(tabs.clone())));
    ui.set_active_tab(1);
    ui.set_pinned_count(1);
    ui.show().unwrap();
    let render = || draw(&window, 1.0, (960.0, 540.0));
    let before = render();
    let slot = |x, y, pin| ui.invoke_tab_drop_index(x, y, pin);
    assert_eq!(slot(15., 20., true), 0);
    assert_eq!(slot(600., 20., true), 1);
    assert_eq!(slot(15., 20., false), 1);
    assert_eq!(slot(810., 20., false), 4);
    for (x, y) in [(-1., 10.), (200., -1.), (200., 36.), (822., 20.)] {
        assert_eq!(slot(x, y, false), -1);
    }

    // At 960px the three regular tabs shrink from 238px to 181.25px on insertion.
    let incoming = tab("Bookmarks", Page::Bookmarks);
    let at = slot(255., 20., false);
    assert_eq!(at, 2);
    ui.set_incoming_tab(incoming.clone());
    ui.set_incoming_index(at);
    let preview = render();
    preview.save(dump.as_deref(), "tab-landing");
    assert_eq!(slot(255., 20., false), at);
    assert!(preview.at(300, 5).r > 200 && before.at(300, 5).r < 100);
    ui.set_incoming_index(-1);
    let cleared = render();
    assert_eq!(&cleared.pixels[..960 * 36], &before.pixels[..960 * 36]);
    ui.set_incoming_tab(TabData {
        pinned: true,
        ..incoming.clone()
    });
    ui.set_incoming_index(slot(600., 20., true));
    let pinned = render();
    assert!(pinned.at(70, 5).r > 200 && pinned.at(105, 5).r < 100);
    ui.set_incoming_index(-1);
    let mut after = tabs.clone();
    after.insert(at as usize, incoming);
    ui.set_tabs(ModelRc::new(VecModel::from(after)));
    ui.set_active_tab(at);
    let landed = render();
    for y in 7..36 {
        let row = y * 960 + 234..y * 960 + 407;
        assert_eq!(&preview.pixels[row.clone()], &landed.pixels[row]);
    }

    ui.set_tabs(ModelRc::new(VecModel::from(tabs.clone())));
    ui.set_active_tab(1);
    ui.global::<Theme>().set_tab_height(48.);
    draw(&window, 1.5, (960., 540.));
    assert_eq!(slot(255., 47., false), at);
    ui.set_fullscreen(true);
    assert_eq!(slot(255., 20., false), -1);
    ui.set_fullscreen(false);
    render();

    let torn = Rc::new(Cell::new(None));
    ui.on_tear_off_tab({
        let torn = torn.clone();
        move |i, x, y| torn.set(Some((i, x, y)))
    });
    let moved = Rc::new(Cell::new(None));
    ui.on_move_tab({
        let moved = moved.clone();
        move |i, j| moved.set(Some((i, j)))
    });
    let position = LogicalPosition::new(100., 20.);
    let button = PointerEventButton::Left;
    for (x, y) in [(990., 20.), (100., 80.), (-30., 20.), (100., -30.)] {
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(300., 20.),
        });
        assert!(torn.get().is_none());
        let outside = LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerMoved { position: outside });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: outside,
            button,
        });
        assert_eq!(torn.take(), Some((1, 48., 16.)));
        assert!(moved.get().is_none());
    }

    // Inside the strip the same mark shows the slot a reorder will commit.
    let start = LogicalPosition::new(100., 0.);
    let end = LogicalPosition::new(300., 0.);
    ui.set_window_maximized(true);
    render();
    window.dispatch_event(WindowEvent::PointerMoved { position: start });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: start,
        button,
    });
    window.dispatch_event(WindowEvent::PointerMoved { position: end });
    let reordering = render();
    reordering.save(dump.as_deref(), "tab-reorder");
    assert!(reordering.at(400, 5).r > 200 && reordering.at(200, 5).r < 100);
    window.dispatch_event(WindowEvent::PointerReleased {
        position: end,
        button,
    });
    assert_eq!(moved.take(), Some((1, 2)));
    ui.invoke_end_tab_drag();

    // A window's only tab should still carry the whole window after a short drag.
    ui.set_tabs(ModelRc::new(VecModel::from(vec![tabs[1].clone()])));
    ui.set_active_tab(0);
    ui.set_pinned_count(0);
    render();
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(104., 20.),
    });
    assert!(torn.get().is_none());
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(109., 20.),
    });
    assert_eq!(torn.take(), Some((0, 92., 16.)));
}

#[test]
fn the_dots_open_a_menu_that_picks_by_pointer_and_keys() {
    let (Headless { windows, now }, dump) = setup();
    // A browser window on the new tab page, a second tab and a few bookmarks beside it.
    let ui = AppWindow::new().unwrap();
    let browser = windows.borrow().last().unwrap().clone();
    wire_callbacks(&ui, FIRST_WINDOW, &Horizon::default());
    let opened = Rc::new(Cell::new(None));
    ui.on_main_menu({
        let opened = opened.clone();
        move |x, y| opened.set(Some((x, y)))
    });
    ui.set_settings(SettingsData {
        minimal_new_tab: true,
        home_animation: true,
        show_bookmarks_bar: true,
        dark_mode: true,
        ..Default::default()
    });
    let tab = |title: &str, url: &str, page| TabData {
        title: title.into(),
        url: url.into(),
        page,
        ..Default::default()
    };
    ui.set_tabs(ModelRc::new(VecModel::from(vec![
        tab("New Tab", "", Page::NewTab),
        tab(
            "Rust Programming Language",
            "https://www.rust-lang.org/",
            Page::Web,
        ),
    ])));
    let chip = |title: &str, index| BarItemData {
        title: title.into(),
        url: "https://example.com/".into(),
        index,
        ..Default::default()
    };
    ui.set_bar_items(ModelRc::new(VecModel::from(vec![
        chip("GitHub", 0),
        chip("Docs", 1),
        chip("Slint", 2),
    ])));
    ui.set_active_tab(0);
    ui.show().unwrap();
    draw(&browser, 1.0, (WIDTH, HEIGHT));
    // Let the new tab page's logo land.
    for _ in 0..200 {
        now.set(now.get() + FRAME);
        slint::platform::update_timers_and_animations();
        browser.draw_if_needed(|_| {});
    }

    // The ⋮ button sits at the toolbar's right end and hands Rust its bottom-right corner.
    let toolbar_middle = 36.0 + 21.0;
    for x in (1230..1280).rev().step_by(4) {
        press(&browser, x as f32, toolbar_middle);
        if opened.get().is_some() {
            break;
        }
    }
    let (right, bottom) = opened.get().expect("the ⋮ button asks for the menu");
    assert!(
        right > WIDTH - 40.0 && right <= WIDTH,
        "⋮ ends at x {right}"
    );
    assert!(
        bottom > 36.0 && bottom < 36.0 + 42.0,
        "⋮ ends at y {bottom}"
    );
    ui.set_menu_open(true);
    let lit = draw(&browser, 1.0, (WIDTH, HEIGHT));

    // The menu, as main_menu() fills it.
    let menu = MenuWindow::new().unwrap();
    let window = windows.borrow().last().unwrap().clone();
    let entries = main_menu_entries(true, true, false);
    // As Menu does: made with no lines, given them just before it shows, and placed by the size
    // it reports then and again whenever that size changes.
    let model = Rc::new(VecModel::<MenuEntry>::default());
    menu.set_entries(ModelRc::from(model.clone()));
    let natural = {
        let menu = menu.as_weak();
        move || {
            let menu = menu.unwrap();
            (menu.get_natural_width(), menu.get_natural_height())
        }
    };
    let placed = Rc::new(Cell::new((0.0, 0.0)));
    menu.on_size_changed({
        let (placed, natural) = (placed.clone(), natural.clone());
        move || placed.set(natural())
    });
    model.set_vec(entries.clone());
    placed.set(natural());
    let picked = Rc::new(Cell::new(-1));
    menu.on_picked({
        let picked = picked.clone();
        move |i| picked.set(i)
    });
    let dismissed = Rc::new(Cell::new(false));
    menu.on_dismissed({
        let dismissed = dismissed.clone();
        move || dismissed.set(true)
    });
    menu.on_step(move |key, from| {
        let entries: Vec<MenuEntry> = model.iter().collect();
        step(&entries, from, &key)
    });
    menu.show().unwrap();
    menu.invoke_begin();
    let (w, h) = natural();
    // Placed by a smaller size, the menu would grow to the right past ⋮.
    assert_eq!(
        placed.get(),
        (w, h),
        "the menu is placed by the size it shows at"
    );
    let lines = entries.iter().filter(|e| !e.separator).count() as f32;
    let gaps = entries.len() as f32 - lines;
    let expected = 12.0 + lines * 32.0 + gaps * 9.0;
    assert!(
        (h - expected).abs() < 0.5,
        "menu is {h} high, not {expected}"
    );
    assert!((248.0..400.0).contains(&w), "menu is {w} wide");
    let rest = draw(&window, 1.0, (w, h));

    // The pointer lights the line it is over; a click picks it.
    let downloads = entries
        .iter()
        .position(|e| e.id == MainAction::Downloads as i32)
        .unwrap();
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(w / 2.0, middle_of(&entries, downloads)),
    });
    assert_eq!(menu.get_highlighted(), downloads as i32);
    let hover = draw(&window, 1.0, (w, h));
    let y = middle_of(&entries, downloads) as usize;
    let (lit_px, rest_px) = (hover.at(9, y), rest.at(9, y));
    assert!(
        lit_px.r > rest_px.r + 8,
        "the hovered line lights up: {lit_px:?} over {rest_px:?}"
    );
    let shot_1x = hover;
    let shot_2x = draw(&window, 2.0, (w, h));
    press(&window, w / 2.0, middle_of(&entries, downloads));
    assert_eq!(picked.get(), downloads as i32);

    // Keys walk the lines that can be picked; a letter jumps to the next line starting with it.
    key(&window, Key::DownArrow);
    assert_eq!(
        entries[menu.get_highlighted() as usize].id,
        MainAction::Bookmarks as i32
    );
    key(&window, "r");
    assert_eq!(
        entries[menu.get_highlighted() as usize].id,
        MainAction::ReopenClosedTab as i32
    );
    key(&window, Key::End);
    assert_eq!(
        entries[menu.get_highlighted() as usize].id,
        MainAction::Exit as i32
    );
    key(&window, Key::DownArrow);
    assert_eq!(
        entries[menu.get_highlighted() as usize].id,
        MainAction::NewTab as i32
    );
    key(&window, Key::Return);
    assert_eq!(entries[picked.get() as usize].id, MainAction::NewTab as i32);
    key(&window, Key::Escape);
    assert!(dismissed.get());

    // A line that cannot be picked stays dark under the pointer and ignores clicks.
    let off = main_menu_entries(false, false, true);
    menu.set_entries(ModelRc::new(VecModel::from(off.clone())));
    let reopen = off
        .iter()
        .position(|e| e.id == MainAction::ReopenClosedTab as i32)
        .unwrap();
    picked.set(-1);
    press(&window, w / 2.0, middle_of(&off, reopen));
    assert_eq!(picked.get(), -1);
    let dim = draw(&window, 1.0, (w, menu.get_natural_height()));

    lit.save(dump.as_deref(), "browser");
    shot_1x.save(dump.as_deref(), "menu-1x");
    shot_2x.save(dump.as_deref(), "menu-2x");
    dim.save(dump.as_deref(), "menu-off");
    if let Some(dir) = &dump {
        std::fs::write(
            dir.join("menu.txt"),
            format!("button {right} {bottom}\nmenu {w} {h}\n"),
        )
        .expect("positions written");
    }
}
