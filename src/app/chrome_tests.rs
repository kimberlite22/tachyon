//! The browser chrome and its menus drawn into software buffers: the browser window and each
//! menu window into a buffer of its own. Set `TACHYON_SHOT_DIR` to a folder to get the frames
//! as PNGs, with where each menu goes over the browser window (`menus.txt`).

use super::menu::{
    address_menu_entries, bookmark_menu_entries, main_menu_entries, place, place_beside, row_top,
    tab_menu_entries, Anchor, MainAction, TabMenu,
};
use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{LogicalPosition, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

const WIDTH: f32 = 1280.0;
const HEIGHT: f32 = 720.0;
const FRAME: Duration = Duration::from_millis(16);
const SCREEN: Bounds = Bounds {
    left: 0,
    top: 0,
    right: WIDTH as i32,
    bottom: HEIGHT as i32,
};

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

fn click(window: &MinimalSoftwareWindow, x: f32, y: f32, button: PointerEventButton) {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn press(window: &MinimalSoftwareWindow, x: f32, y: f32) {
    click(window, x, y, PointerEventButton::Left);
}

fn hover(window: &MinimalSoftwareWindow, x: f32, y: f32) {
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(x, y),
    });
}

fn key(window: &MinimalSoftwareWindow, text: impl Into<SharedString>) {
    let text = text.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

/// Where line `i` of a menu has its middle, from the top of its window.
fn middle_of(entries: &[MenuEntry], i: usize) -> f32 {
    row_top(entries, i) + 16.0
}

/// A made-up site icon: a disc in one color.
fn site_icon(r: u8, g: u8, b: u8) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(32, 32);
    for (i, p) in buffer.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i % 32) as f32 - 15.5, (i / 32) as f32 - 15.5);
        let edge = (15.0 - (x * x + y * y).sqrt()).clamp(0.0, 1.0);
        *p = Rgba8Pixel::new(r, g, b, (edge * 255.0) as u8);
    }
    Image::from_rgba8(buffer)
}

/// A menu window with `entries`, shown, and the buffer it draws into.
struct Open {
    menu: MenuWindow,
    window: Rc<MinimalSoftwareWindow>,
    entries: Vec<MenuEntry>,
    size: (f32, f32),
}

fn open(windows: &RefCell<Vec<Rc<MinimalSoftwareWindow>>>, entries: Vec<MenuEntry>) -> Open {
    let menu = MenuWindow::new().unwrap();
    let window = windows.borrow().last().unwrap().clone();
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
    menu.set_icons(
        entries
            .iter()
            .any(|e| !e.icon.is_empty() || e.image.size().width > 0),
    );
    model.set_vec(entries.clone());
    placed.set(natural());
    menu.show().unwrap();
    let size = natural();
    // Placed by a smaller size, a menu would grow past its button or off the screen.
    assert_eq!(
        placed.get(),
        size,
        "a menu is placed by the size it shows at"
    );
    Open {
        menu,
        window,
        entries,
        size,
    }
}

impl Open {
    fn hover_line(&self, i: usize) {
        hover(&self.window, self.size.0 / 2.0, middle_of(&self.entries, i));
    }

    fn line_of(&self, id: i32) -> usize {
        self.entries
            .iter()
            .position(|e| e.id == id && !e.separator)
            .unwrap()
    }

    fn draw(&self, scale: f32) -> Shot {
        draw(&self.window, scale, self.size)
    }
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
fn roblox_picker_selects_a_login_in_place() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    let url = "https://www.roblox.com/home";
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Home - Roblox".into(),
        url: url.into(),
        page: Page::Web,
        ..Default::default()
    }])));
    ui.set_page(Page::Web);
    ui.set_address(url.into());
    ui.set_show_accounts(true);
    ui.set_accounts_open(true);
    let rows = [
        "PineGrove",
        "AmberFox",
        "Orchard_2",
        "MapleLeaf",
        "BlueLantern",
        "RedPanda",
        "RockPool",
    ]
    .iter()
    .enumerate()
    .map(|(i, name)| RobloxAccount {
        label: format!("@{name}").into(),
        key: i.to_string().into(),
        current: i == 1,
    })
    .collect::<Vec<_>>();
    ui.set_account_rows(ModelRc::new(VecModel::from(rows.clone())));
    let selected = Rc::new(RefCell::new(SharedString::new()));
    ui.on_switch_account({
        let selected = selected.clone();
        move |key| *selected.borrow_mut() = key
    });
    let closed = Rc::new(Cell::new(false));
    ui.on_close_accounts({
        let closed = closed.clone();
        move || closed.set(true)
    });
    ui.show().unwrap();
    ui.invoke_focus_account_search();
    let render = || draw(&window, 1.0, (960., 620.));
    render();
    render().save(dump.as_deref(), "roblox-accounts");
    // The third row is below the title and search field in the centered card.
    press(&window, 430., 330.);
    assert_eq!(selected.borrow().as_str(), "2");
    ui.set_account_rows(ModelRc::new(VecModel::from(vec![rows[6].clone()])));
    ui.invoke_focus_account_search();
    draw(&window, 1.0, (520., 360.)).save(dump.as_deref(), "roblox-small");
    key(&window, Key::Return);
    assert_eq!(selected.borrow().as_str(), "6");
    key(&window, Key::Escape);
    assert!(closed.get());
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
fn every_menu_opens_picks_and_draws_in_the_browsers_look() {
    let (Headless { windows, now }, dump) = setup();
    let tick = |ms: u64| {
        for _ in 0..ms / 16 {
            now.set(now.get() + FRAME);
            slint::platform::update_timers_and_animations();
        }
    };
    let mut places = Vec::new();

    // A browser window on the new tab page, a second tab, a folder and a few bookmarks.
    let ui = AppWindow::new().unwrap();
    let browser = windows.borrow().last().unwrap().clone();
    wire_callbacks(&ui, FIRST_WINDOW, &Horizon::default());
    let main_at = Rc::new(Cell::new(None));
    ui.on_main_menu({
        let main_at = main_at.clone();
        move |x, y| main_at.set(Some((x, y)))
    });
    let folder_at = Rc::new(RefCell::new(None));
    ui.on_bookmark_folder_menu({
        let folder_at = folder_at.clone();
        move |path, x, y, w, h| *folder_at.borrow_mut() = Some((path, [x, y, w, h]))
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
    let chip = |title: &str, url: &str, index, folder| BarItemData {
        title: title.into(),
        url: url.into(),
        index,
        folder,
        ..Default::default()
    };
    ui.set_bar_items(ModelRc::new(VecModel::from(vec![
        chip("Work", "Work", -1, true),
        chip("GitHub", "https://github.com/", 0, false),
        chip("Docs", "https://doc.rust-lang.org/", 1, false),
    ])));
    ui.set_active_tab(0);
    ui.show().unwrap();
    draw(&browser, 1.0, (WIDTH, HEIGHT));
    // Let the new tab page's logo land.
    for _ in 0..200 {
        tick(16);
        browser.draw_if_needed(|_| {});
    }
    let plain = draw(&browser, 1.0, (WIDTH, HEIGHT));

    // The ⋮ button sits at the toolbar's right end and hands Rust its bottom-right corner.
    let toolbar_middle = 36.0 + 21.0;
    for x in (1230..1280).rev().step_by(4) {
        press(&browser, x as f32, toolbar_middle);
        if main_at.get().is_some() {
            break;
        }
    }
    let (right, bottom) = main_at.get().expect("the ⋮ button asks for the menu");
    assert!(
        right > WIDTH - 40.0 && right <= WIDTH,
        "⋮ ends at x {right}"
    );
    assert!(
        bottom > 36.0 && bottom < 36.0 + 42.0,
        "⋮ ends at y {bottom}"
    );
    // A folder chip hands Rust its path and where it is.
    let bar_middle = 36.0 + 42.0 + 14.0;
    for x in (10..200).step_by(4) {
        press(&browser, x as f32, bar_middle);
        if folder_at.borrow().is_some() {
            break;
        }
    }
    let (path, [cx, cy, cw, ch]) = folder_at.borrow().clone().expect("the folder chip opens");
    assert_eq!(path, "Work");
    assert!(
        cw > 30.0 && ch > 15.0 && cy > 36.0 + 42.0,
        "chip at {cx},{cy} {cw}x{ch}"
    );
    ui.set_menu_open(true);
    let lit = draw(&browser, 1.0, (WIDTH, HEIGHT));
    let px = |v: f32| v.round() as i32;

    // The ⋮ menu: sized by its lines, lit under the pointer, picking by click and keys.
    let main = open(&windows, main_menu_entries(true, true, false));
    let lines = main.entries.iter().filter(|e| !e.separator).count() as f32;
    let gaps = main.entries.len() as f32 - lines;
    let expected = 12.0 + lines * 32.0 + gaps * 9.0;
    assert!(
        (main.size.1 - expected).abs() < 0.5,
        "menu is {} high, not {expected}",
        main.size.1
    );
    assert!((220.0..=440.0).contains(&main.size.0));
    let picked = Rc::new(Cell::new((-1, false)));
    let settled = Rc::new(Cell::new(-2));
    let keys = Rc::new(RefCell::new(Vec::<String>::new()));
    let listen = |open: &Open| {
        let (picked, settled, keys) = (picked.clone(), settled.clone(), keys.clone());
        open.menu
            .on_picked(move |i, new_tab| picked.set((i, new_tab)));
        open.menu.on_settled(move |i| settled.set(i));
        open.menu.on_key(move |k| keys.borrow_mut().push(k.into()));
    };
    listen(&main);
    let rest = main.draw(1.0);
    let downloads = main.line_of(MainAction::Downloads.id());
    main.hover_line(downloads);
    assert_eq!(main.menu.get_highlighted(), downloads as i32);
    // It settles once the pointer rests there.
    assert_eq!(settled.get(), -2);
    tick(240);
    assert_eq!(settled.get(), downloads as i32);
    let hot = main.draw(1.0);
    let y = middle_of(&main.entries, downloads) as usize;
    let (lit_px, rest_px) = (hot.at(9, y), rest.at(9, y));
    assert!(
        lit_px.r > rest_px.r + 8,
        "the hovered line lights up: {lit_px:?} over {rest_px:?}"
    );
    let main_2x = main.draw(2.0);
    press(
        &main.window,
        main.size.0 / 2.0,
        middle_of(&main.entries, downloads),
    );
    assert_eq!(picked.get(), (downloads as i32, false));
    let history = main.line_of(MainAction::History.id());
    click(
        &main.window,
        main.size.0 / 2.0,
        middle_of(&main.entries, history),
        PointerEventButton::Middle,
    );
    assert_eq!(picked.get(), (history as i32, true));
    main.menu.invoke_begin();
    for k in [
        Key::DownArrow.into(),
        SharedString::from("r"),
        Key::End.into(),
        Key::RightArrow.into(),
        Key::LeftArrow.into(),
        Key::Return.into(),
        Key::Escape.into(),
        Key::Alt.into(),
    ] {
        key(&main.window, k);
    }
    assert_eq!(
        *keys.borrow(),
        ["down", "r", "last", "right", "left", "enter", "escape", "close"]
    );
    let main_place = place(
        Anchor::Below {
            button: Bounds {
                left: px(right - 32.0),
                top: px(bottom - 32.0),
                right: px(right),
                bottom: px(bottom),
            },
            right_aligned: true,
        },
        (px(main.size.0), px(main.size.1)),
        SCREEN,
        4,
    );
    places.push(("main", main_place));

    // A line that cannot be picked stays dark under the pointer and ignores clicks.
    let off = open(&windows, main_menu_entries(false, false, true));
    listen(&off);
    let reopen = off.line_of(MainAction::ReopenClosedTab.id());
    picked.set((-1, false));
    press(
        &off.window,
        off.size.0 / 2.0,
        middle_of(&off.entries, reopen),
    );
    assert_eq!(picked.get(), (-1, false));
    let off_shot = off.draw(1.0);

    // A tab's right-click menu: words only, hanging from the pointer over the second tab.
    let tab_menu = open(
        &windows,
        tab_menu_entries(&TabMenu {
            discard: "Discard tab (182 MB)".into(),
            can_discard: true,
            can_move_left: true,
            others: true,
            can_reopen: true,
            ..Default::default()
        }),
    );
    assert!(!tab_menu.menu.get_icons());
    tab_menu.hover_line(1);
    let tab_shot = tab_menu.draw(1.0);
    let tab_place = place(
        Anchor::Pointer((330, 20)),
        (px(tab_menu.size.0), px(tab_menu.size.1)),
        SCREEN,
        4,
    );
    places.push(("tab", tab_place));

    // A bookmarks folder below its chip, with a folder of its own open beside it.
    let mark = |id: i32, label: &str, image: Option<Image>| {
        let mut line = menu::line(id, label, "", "globe");
        line.image = image.unwrap_or_default();
        line
    };
    let mut reading = menu::line(-1, "Reading", "", "folder");
    reading.submenu = true;
    let folder = open(
        &windows,
        vec![
            mark(
                0,
                "Rust Programming Language",
                Some(site_icon(0xe0, 0x6c, 0x2f)),
            ),
            mark(1, "GitHub", Some(site_icon(0xf0, 0xf0, 0xf0))),
            mark(2, "Slint documentation", Some(site_icon(0x2d, 0x7d, 0xe6))),
            mark(3, "Hacker News", None),
            reading,
        ],
    );
    assert!(folder.menu.get_icons());
    let reading_line = 4;
    folder.menu.set_open_row(reading_line as i32);
    folder.hover_line(reading_line);
    let sub = open(
        &windows,
        vec![
            mark(4, "The Rust Programming Language", None),
            mark(5, "The Rustonomicon", Some(site_icon(0x9b, 0x59, 0xb6))),
            mark(6, "Asynchronous Programming in Rust", None),
        ],
    );
    sub.hover_line(1);
    // The folder line stays lit while the pointer is over the menu beside it.
    hover(&folder.window, -50.0, -50.0);
    assert_eq!(folder.menu.get_highlighted(), reading_line as i32);
    let folder_shot = folder.draw(1.0);
    let sub_shot = sub.draw(1.0);
    let chip = Bounds {
        left: px(cx),
        top: px(cy),
        right: px(cx + cw),
        bottom: px(cy + ch),
    };
    let folder_place = place(
        Anchor::Below {
            button: chip,
            right_aligned: false,
        },
        (px(folder.size.0), px(folder.size.1)),
        SCREEN,
        4,
    );
    let parent = Bounds {
        left: folder_place.0,
        top: folder_place.1,
        right: folder_place.0 + px(folder.size.0),
        bottom: folder_place.1 + px(folder.size.1),
    };
    let line_top = parent.top + px(row_top(&folder.entries, reading_line));
    let sub_place = place_beside(
        parent,
        line_top,
        (px(sub.size.0), px(sub.size.1)),
        SCREEN,
        2,
        6,
    );
    assert_eq!(sub_place.0, parent.right - 2);
    assert_eq!(sub_place.1, line_top - 6);
    places.push(("folder", folder_place));
    places.push(("sub", sub_place));

    // A bookmark's right-click menu, and the address bar's.
    let bookmark = open(&windows, bookmark_menu_entries());
    bookmark.hover_line(1);
    let bookmark_shot = bookmark.draw(1.0);
    places.push((
        "bookmark",
        place(
            Anchor::Pointer((px(cx + cw) + 40, px(cy + ch / 2.0))),
            (px(bookmark.size.0), px(bookmark.size.1)),
            SCREEN,
            4,
        ),
    ));
    let address = open(&windows, address_menu_entries());
    address.hover_line(4);
    let address_shot = address.draw(1.0);
    places.push((
        "address",
        place(
            Anchor::Pointer((420, 57)),
            (px(address.size.0), px(address.size.1)),
            SCREEN,
            4,
        ),
    ));

    plain.save(dump.as_deref(), "browser");
    lit.save(dump.as_deref(), "browser-lit");
    hot.save(dump.as_deref(), "main");
    main_2x.save(dump.as_deref(), "main-2x");
    off_shot.save(dump.as_deref(), "main-off");
    tab_shot.save(dump.as_deref(), "tab");
    folder_shot.save(dump.as_deref(), "folder");
    sub_shot.save(dump.as_deref(), "sub");
    bookmark_shot.save(dump.as_deref(), "bookmark");
    address_shot.save(dump.as_deref(), "address");
    if let Some(dir) = &dump {
        let mut text = format!("button {right} {bottom}\nchip {cx} {cy} {cw} {ch}\n");
        for (name, (x, y)) in places {
            text += &format!("{name} {x} {y}\n");
        }
        std::fs::write(dir.join("menus.txt"), text).expect("places written");
    }
}
