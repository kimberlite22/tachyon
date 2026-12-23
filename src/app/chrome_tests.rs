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

    /// Whether anything inside the rectangle (x, y, width, height) differs between two shots.
    /// For "it appeared" checks: a single pixel can land on plain background.
    fn differs(&self, other: &Shot, [x, y, width, height]: [usize; 4]) -> bool {
        (y..y + height).any(|y| (x..x + width).any(|x| self.at(x, y) != other.at(x, y)))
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

impl Headless {
    /// Creates an `AppWindow` with reduced motion enabled so tests on the frozen headless clock
    /// do not see tabs or notices mid-animation. Animation tests opt back in with `animated_window`.
    fn app_window(&self) -> (AppWindow, Rc<MinimalSoftwareWindow>) {
        let ui = AppWindow::new().unwrap();
        ui.set_reduced_motion(true);
        let window = self.windows.borrow().last().unwrap().clone();
        (ui, window)
    }

    /// Creates an `AppWindow` with motion enabled for tests that advance the headless clock.
    fn animated_window(&self) -> (AppWindow, Rc<MinimalSoftwareWindow>) {
        let ui = AppWindow::new().unwrap();
        ui.set_reduced_motion(false);
        let window = self.windows.borrow().last().unwrap().clone();
        (ui, window)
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
    let (ui, window) = screen.app_window();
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
    tab_drag::connect(&ui);
    ui.show().unwrap();
    let render = || draw(&window, 1.0, (960.0, 540.0));
    let before = render();
    // Where a tab from another window, held at (x, y), would land; -1 off the strip.
    let slot = |x, y, pinned| {
        let held = TabData {
            pinned,
            ..tab("Bookmarks", Page::Bookmarks)
        };
        tab_drag::arrival_at(&ui, x, y, &held).map_or(-1, |at| at as i32)
    };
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
fn pc_settings_change_only_the_selected_mode() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Settings".into(),
        url: "tachyon://settings".into(),
        page: Page::Settings,
        ..Default::default()
    }])));
    let changes = Rc::new(RefCell::new(Vec::new()));
    ui.on_pc_allowed(|mode| mode == "guide");
    ui.on_set_pc_allowed({
        let changes = changes.clone();
        move |mode, enabled| {
            changes.borrow_mut().push((mode.to_string(), enabled));
            enabled
        }
    });
    ui.set_pc_access_available(true);
    ui.set_settings(SettingsData {
        mcp_host: "127.0.0.1".into(),
        mcp_enabled: true,
        ..Default::default()
    });
    ui.set_settings_section(3);
    ui.set_page(Page::Settings);
    ui.show().unwrap();
    let mut shot = draw(&window, 1., (1024., 640.));
    // Locate the only active switch, independent of the window chrome height.
    let (y, x) = (135..365)
        .find_map(|y| {
            let white: Vec<_> = (840..990).filter(|&x| shot.at(x, y).r > 240).collect();
            (white.len() > 19).then(|| (y + 6, white[0] + 8))
        })
        .expect("guidance enabled");
    for row in y - 100..=y + 77 {
        for col in 244..=987 {
            if row <= y - 99 || row >= y + 76 || col <= 245 || col >= 986 {
                shot.pixels[row * shot.width + col] = Rgb8Pixel {
                    r: 100,
                    g: 203,
                    b: 255,
                };
            }
        }
    }
    shot.save(dump.as_deref(), "pc-settings");
    assert!(changes.borrow().is_empty());
    press(&window, x as f32, y as f32);
    assert_eq!(&*changes.borrow(), &[("guide".to_string(), false)]);
}

/// `shot` as Windows shows the notice: cut to `cards` (window pixels, corners of `radius`) on a
/// dark screen, framed as Tachyon Desk frames its own notices.
fn on_screen(shot: &Shot, cards: &[[f32; 4]], radius: f32) -> Shot {
    let inside = |x: f32, y: f32| {
        cards.iter().any(|&[left, top, width, height]| {
            let (dx, dy) = (
                (left + radius - x).max(x - (left + width - radius)).max(0.),
                (top + radius - y).max(y - (top + height - radius)).max(0.),
            );
            x >= left
                && x < left + width
                && y >= top
                && y < top + height
                && dx * dx + dy * dy <= radius * radius
        })
    };
    let (pad, (w, h)) = (24, (shot.width, shot.height));
    let screen = Rgb8Pixel {
        r: 20,
        g: 20,
        b: 20,
    };
    let mut framed = Shot {
        width: w + pad * 2,
        height: h + pad * 2,
        pixels: vec![screen; (w + pad * 2) * (h + pad * 2)],
    };
    for y in 0..h {
        for x in 0..w {
            if inside(x as f32 + 0.5, y as f32 + 0.5) {
                framed.pixels[(y + pad) * framed.width + x + pad] = shot.at(x, y);
            }
        }
    }
    for y in pad - 6..h + pad + 6 {
        for x in pad - 6..w + pad + 6 {
            if y <= pad - 5 || y >= h + pad + 4 || x <= pad - 5 || x >= w + pad + 4 {
                framed.pixels[y * framed.width + x] = Rgb8Pixel {
                    r: 100,
                    g: 203,
                    b: 255,
                };
            }
        }
    }
    framed
}

#[test]
fn approval_notice_stacks_requests_and_spreads_them_into_a_list() {
    let (screen, dump) = setup();
    let notice = ApprovalNotice::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    let answers = Rc::new(RefCell::new(Vec::new()));
    notice.on_answer({
        let answers = answers.clone();
        move |id, allowed| answers.borrow_mut().push((id, allowed))
    });
    let reasons = [
        "Delete the Upload API key on create.roblox.com",
        "Buy the Roblox Premium 1000 monthly plan with the saved card, then turn on \
            two-step verification for the account",
        "Post the release notes in #announcements as the user",
        "Remove the old payment card from the Steam account",
    ];
    assert!(reasons
        .iter()
        .all(|r| r.chars().count() <= mcp::agent::REASON_LIMIT));
    // As Rust shows them: oldest first, in front.
    let model = Rc::new(VecModel::<ApprovalRequest>::default());
    notice.set_requests(ModelRc::from(model.clone()));
    let waiting = |count: usize| {
        model.set_vec(
            (0..count)
                .map(|i| ApprovalRequest {
                    id: i as i32,
                    reason: reasons[i].into(),
                })
                .collect::<Vec<_>>(),
        )
    };
    notice.show().unwrap();
    let size = || (notice.get_natural_width(), notice.get_natural_height());
    let shoot = |name: &str| {
        let (width, height) = size();
        let behind = notice.get_behind() as usize;
        let shot = draw(&window, 1., (width, height));
        let cards = approval::cards(
            (width, height),
            behind,
            notice.get_peek(),
            notice.get_inset(),
        );
        on_screen(&shot, &cards, notice.get_radius()).save(dump.as_deref(), name);
        draw(&window, 2., (width, height)).save(dump.as_deref(), &format!("{name}-2x"));
        shot
    };

    waiting(1);
    shoot("approval-notice");
    let (width, single) = size();
    assert_eq!(width, 500.);
    assert!(
        (55. ..=85.).contains(&single),
        "one line of reason: {single}"
    );
    assert_eq!(notice.get_behind(), 0);

    // Two more agents ask: their cards peek out above the first one, which stays in front.
    waiting(3);
    let stack = shoot("approval-notice-stack");
    assert_eq!(notice.get_behind(), 2);
    assert_eq!(size().1, single + 2. * notice.get_peek());
    // The card behind shows its edge above the front card, inset from the sides.
    assert!(stack.at(250, 0).r > 20 && stack.at(4, 0).r < 20);
    let front = size().1 - single / 2.;
    press(&window, width - 9. - 40. - 33., front);
    assert_eq!(*answers.borrow(), [(0, true)]);

    // A fourth arrives, still two cards behind. A click on them spreads all four out, oldest
    // first as they expire, and the list scrolls past three.
    waiting(4);
    assert_eq!(notice.get_behind(), 2);
    press(&window, width / 2., 2.);
    assert!(notice.get_expanded());
    shoot("approval-notice-list");
    let tall = size().1;
    assert_eq!(tall, 36. + 1. + 203. + 2.);
    press(&window, width - 9. - 16., 38. + single / 2.);
    assert_eq!(answers.borrow().last(), Some(&(0, false)));
    window.dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(width / 2., tall / 2.),
        delta_x: 0.,
        delta_y: -1000.,
    });
    // The wheel scrolls smoothly; let it arrive.
    screen
        .now
        .set(screen.now.get() + Duration::from_millis(400));
    slint::platform::update_timers_and_animations();
    shoot("approval-notice-list-end");
    press(&window, width - 9. - 40. - 33., tall - 1. - single / 2.);
    assert_eq!(answers.borrow().last(), Some(&(3, true)));

    // The header folds the list back into the stack, as does a single request left.
    press(&window, width - 9. - 16., 18.);
    assert!(!notice.get_expanded());
    press(&window, width / 2., 2.);
    assert!(notice.get_expanded());
    waiting(1);
    slint::platform::update_timers_and_animations();
    assert!(!notice.get_expanded());
    assert_eq!(size().1, single);
}

#[test]
fn desktop_tab_controls_and_empty_state() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    assert_eq!(page_of("tachyon://desk"), Page::Desk);
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Desk".into(),
        url: "tachyon://desk".into(),
        page: Page::Desk,
        agent: true,
        ..Default::default()
    }])));
    ui.set_page(Page::Desk);
    ui.set_desk_error("Start the paired Windows session.".into());
    let empty = draw(&window, 1., (960., 600.));
    empty.save(dump.as_deref(), "desk-offline");
    ui.set_desk_mode("agent".into());
    ui.set_desk_task("Checking downloads".into());
    ui.set_desk_error("".into());
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(1280, 720);
    for (i, p) in buffer.make_mut_slice().iter_mut().enumerate() {
        let x = i % 1280;
        let y = i / 1280;
        let c = if y > 662 {
            [21, 25, 38, 255]
        } else {
            [24, 36 + (x / 20) as u8, 66 + (y / 7) as u8, 255]
        };
        *p = Rgba8Pixel::new(c[0], c[1], c[2], c[3]);
    }
    ui.set_desk_image(Image::from_rgba8(buffer));
    let clicked = Rc::new(RefCell::new(String::new()));
    let action = clicked.clone();
    ui.on_desk_action(move |verb, _, _, _| *action.borrow_mut() = verb.into());
    let live = draw(&window, 1., (960., 600.));
    live.save(dump.as_deref(), "desk-live");
    assert!(live.differs(&empty, [460, 320, 40, 20]));
    press(&window, 480., 330.);
    assert_eq!(clicked.borrow().as_str(), "up");
    assert_eq!(page_of("tachyon://desk/2"), Page::Desk);
    ui.set_tabs(ModelRc::new(VecModel::from(vec![
        TabData {
            title: "Tachyon Desk".into(),
            url: "tachyon://desk".into(),
            page: Page::Desk,
            agent: true,
            ..Default::default()
        },
        TabData {
            title: "Tachyon Desk 2".into(),
            url: "tachyon://desk/2".into(),
            page: Page::Desk,
            agent: true,
            ..Default::default()
        },
    ])));
    ui.set_active_tab(1);
    ui.set_desk_slot(2);
    ui.set_desk_name("Tachyon Desk 2".into());
    ui.set_desk_task("Reviewing changes".into());
    draw(&window, 1., (960., 600.)).save(dump.as_deref(), "desk-numbered");
}

#[test]
fn notices_stack_each_with_its_own_buttons() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let icon = site_icon(66, 133, 244);
    let tabs: Vec<TabData> = ["GitHub", "Tachyon", "YouTube"]
        .into_iter()
        .map(|title| TabData {
            title: title.into(),
            page: Page::Web,
            favicon: icon.clone(),
            ..Default::default()
        })
        .collect();
    ui.set_tabs(ModelRc::new(VecModel::from(tabs)));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    let copied = Rc::new(Cell::new(0));
    let closed = Rc::new(Cell::new(0));
    let restarted = Rc::new(Cell::new(false));
    ui.on_copy_notice_details({
        let copied = copied.clone();
        move |id| copied.set(id)
    });
    ui.on_dismiss_notice({
        let closed = closed.clone();
        move |id| closed.set(id)
    });
    ui.on_restart_to_update({
        let restarted = restarted.clone();
        move || restarted.set(true)
    });
    ui.show().unwrap();
    let (width, height) = (1100usize, 360usize);
    let size = (width as f32, height as f32);
    let plain = draw(&window, 1., size);

    let crash = NoticeData {
        id: 1,
        text: "Tachyon crashed at 01:48. Your tabs are back.".into(),
        details: true,
        ..Default::default()
    };
    let notices = Rc::new(VecModel::from(vec![crash.clone()]));
    ui.set_notices(ModelRc::from(notices.clone()));
    let one = draw(&window, 1., size);
    one.save(dump.as_deref(), "notice-crash");

    // The rows a notice covers at column `x`, from the toolbar down.
    let rows = |shot: &Shot, x: usize| -> Vec<usize> {
        (0..height)
            .filter(|&y| shot.at(x, y) != plain.at(x, y))
            .collect()
    };
    let right = width - 3;
    let first = rows(&one, right);
    let (top, row) = (first[0], first.len());
    assert!((40..=46).contains(&row), "one notice is {row} px tall");

    // Copy details sits left of the close button, in the middle of its row.
    let copy_x = (width - 8 - 28 - 12 - 30) as f32;
    let middle = |n: usize| (top + n * (row + 1) + row / 2) as f32;
    press(&window, copy_x, middle(0));
    assert_eq!(
        copied.get(),
        1,
        "Copy details copies the crash notice's details"
    );

    // Two more stack under it instead of hiding it.
    notices.push(NoticeData {
        id: 2,
        text: "Downloaded Tachyon 0.1.0.320. Restart to install.".into(),
        restart: true,
        ..Default::default()
    });
    notices.push(NoticeData {
        id: 3,
        text: "Could not open Roblox profile. The profile folder is in use.".into(),
        ..Default::default()
    });
    let three = draw(&window, 1., size);
    three.save(dump.as_deref(), "notices-stacked");
    let stacked = rows(&three, right);
    assert!(
        stacked.len() >= 3 * row,
        "three rows: {} px for {row} px each",
        stacked.len()
    );
    // The crash notice keeps its place at the top.
    assert!((top..top + row).all(|y| three.at(right, y) == one.at(right, y)));

    press(&window, copy_x, middle(0));
    assert_eq!(copied.get(), 1);
    let close_x = (width - 8 - 14) as f32;
    press(&window, close_x, middle(2));
    assert_eq!(closed.get(), 3, "each notice closes on its own");
    // Restart now sits where Copy details sits on the first row.
    press(&window, copy_x + 10., middle(1));
    assert!(restarted.get(), "the update notice offers Restart now");

    notices.remove(0);
    draw(&window, 1., (720., 360.)).save(dump.as_deref(), "notices-narrow");
    notices.set_vec(vec![
        NoticeData {
            text: "Tachyon restarted after a display error. Your tabs are back.".into(),
            id: 4,
            details: true,
            ..Default::default()
        },
        crash,
    ]);
    draw(&window, 1.5, size).save(dump.as_deref(), "notices-150");
}

/// `shot` with a 2-pixel frame in the review blue around rows `top..=bottom`, columns
/// `left..=right`: what changed, for the screenshots the user reviews.
fn framed(shot: &Shot, [left, top, right, bottom]: [usize; 4]) -> Shot {
    let mut out = Shot {
        width: shot.width,
        height: shot.height,
        pixels: shot.pixels.clone(),
    };
    let blue = Rgb8Pixel {
        r: 100,
        g: 203,
        b: 255,
    };
    for y in top..=bottom.min(shot.height - 1) {
        for x in left..=right.min(shot.width - 1) {
            if y < top + 2 || y + 2 > bottom || x < left + 2 || x + 2 > right {
                out.pixels[y * shot.width + x] = blue;
            }
        }
    }
    out
}

#[test]
fn a_site_asks_to_notify_over_its_own_tab() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let icon = site_icon(234, 67, 53);
    let tabs: Vec<TabData> = ["Inbox (3) - Gmail", "Tachyon"]
        .into_iter()
        .map(|title| TabData {
            title: title.into(),
            page: Page::Web,
            favicon: icon.clone(),
            ..Default::default()
        })
        .collect();
    ui.set_tabs(ModelRc::new(VecModel::from(tabs)));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    ui.set_address("https://mail.google.com/mail/u/0/#inbox".into());
    let answers = Rc::new(RefCell::new(Vec::new()));
    ui.on_answer_site_prompt({
        let answers = answers.clone();
        move |answer| answers.borrow_mut().push(answer)
    });
    ui.show().unwrap();
    let (width, height) = (1100usize, 360usize);
    let size = (width as f32, height as f32);
    let plain = draw(&window, 1., size);
    plain.save(dump.as_deref(), "site-prompt-before");

    ui.set_site_prompt("mail.google.com".into());
    let asked = draw(&window, 1., size);
    let rows: Vec<usize> = (0..height)
        .filter(|&y| (0..width).any(|x| asked.at(x, y) != plain.at(x, y)))
        .collect();
    let (top, bottom) = (rows[0], *rows.last().unwrap());
    let row = bottom - top + 1;
    assert!(
        (40..=46).contains(&row),
        "the question is one row: {row} px"
    );
    framed(&asked, [0, top - 2, width - 1, top + row + 1]).save(dump.as_deref(), "site-prompt");

    // Allow is the one white button: its fill shows above its label.
    let middle = top + row / 2;
    let white: Vec<usize> = (width / 2..width)
        .filter(|&x| {
            let p = asked.at(x, middle - 10);
            p.r > 240 && p.g > 240 && p.b > 240
        })
        .collect();
    assert!(
        white.len() > 30,
        "Allow is drawn in white: {} px",
        white.len()
    );
    let (allow_left, allow_right) = (white[0], *white.last().unwrap());
    let close_x = (width - 8 - 14) as f32;
    assert!(
        allow_right < width - 8 - 28,
        "Allow sits left of the close button"
    );
    press(
        &window,
        ((allow_left + allow_right) / 2) as f32,
        middle as f32,
    );
    press(&window, (allow_left - 12 - 20) as f32, middle as f32);
    press(&window, close_x, middle as f32);
    assert_eq!(
        *answers.borrow(),
        [1, 2, 0],
        "Allow, Block, and the close button"
    );

    // Notices go under it, so neither hides the other. The pointer leaves the close button
    // first so the picture shows the row at rest.
    hover(&window, 4., (height - 4) as f32);
    ui.set_notices(ModelRc::new(VecModel::from(vec![NoticeData {
        id: 1,
        text: "discord.com tried to turn on push messages. Tachyon turns them off because they \
               go through Google's servers. The site can still notify while it is open in a tab."
            .into(),
        ..Default::default()
    }])));
    let both = draw(&window, 1., size);
    assert!((top..top + row).all(|y| both.at(width - 3, y) == asked.at(width - 3, y)));
    let below: Vec<usize> = (top + row..height)
        .filter(|&y| both.at(width - 3, y) != plain.at(width - 3, y))
        .collect();
    assert!(below.len() >= 40, "the notice sits under the question");
    framed(&both, [0, top - 2, width - 1, *below.last().unwrap() + 2])
        .save(dump.as_deref(), "site-prompt-and-notice");
}

#[test]
fn settings_list_the_sites_with_their_notifications() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Settings".into(),
        url: "tachyon://settings".into(),
        page: Page::Settings,
        ..Default::default()
    }])));
    ui.set_settings(SettingsData {
        search_url: "https://www.google.com/search?q={}".into(),
        notify_in_background: true,
        ..Default::default()
    });
    let site = |origin: &str, allowed| SiteData {
        origin: origin.into(),
        site: origin.trim_start_matches("https://").into(),
        allowed,
    };
    ui.set_notify_sites(ModelRc::new(VecModel::from(vec![
        site("https://mail.google.com", true),
        site("https://app.slack.com", false),
        site("https://discord.com", true),
    ])));
    let changes = Rc::new(RefCell::new(Vec::new()));
    ui.on_set_site_notifications({
        let changes = changes.clone();
        move |origin, allowed| changes.borrow_mut().push(format!("{origin} {allowed}"))
    });
    ui.on_forget_site_notifications({
        let changes = changes.clone();
        move |origin| changes.borrow_mut().push(format!("{origin} forget"))
    });
    let saved = Rc::new(RefCell::new(None));
    ui.on_save_settings({
        let saved = saved.clone();
        move |s| *saved.borrow_mut() = Some(s.notify_in_background)
    });
    ui.set_settings_section(0);
    ui.set_page(Page::Settings);
    ui.show().unwrap();
    let (width, height) = (1024usize, 720usize);
    let shot = draw(&window, 1., (width as f32, height as f32));
    // The switches that are on: Notify from background tabs, mail.google.com, discord.com.
    let mut on = Vec::new();
    let mut y = 100;
    while y < height {
        let white: Vec<usize> = (width / 2..width - 20)
            .filter(|&x| shot.at(x, y).r > 240 && shot.at(x, y).g > 240)
            .collect();
        if white.len() > 19 && white.windows(2).all(|w| w[1] - w[0] < 4) {
            on.push((y + 6, white[0] + 8, *white.last().unwrap()));
            y += 24;
        } else {
            y += 1;
        }
    }
    assert_eq!(on.len(), 3, "three switches are on: {on:?}");
    let (first, last) = (on[0], on[2]);
    // From the Notifications heading above the first switch to the last site's row.
    let left = (0..width / 2)
        .find(|&x| (first.0 - 60..last.0).any(|y| shot.at(x, y).r > 200))
        .unwrap_or(250);
    framed(&shot, [left - 12, first.0 - 62, first.2 + 12, last.0 + 26])
        .save(dump.as_deref(), "notification-settings");

    press(&window, on[1].1 as f32, on[1].0 as f32);
    assert_eq!(*changes.borrow(), ["https://mail.google.com false"]);
    // Remove sits left of its row's switch.
    press(&window, (last.1 - 8 - 24 - 20) as f32, last.0 as f32);
    assert_eq!(changes.borrow()[1], "https://discord.com forget");
    press(&window, first.1 as f32, first.0 as f32);
    assert_eq!(
        *saved.borrow(),
        Some(false),
        "the background switch saves the setting"
    );
}

/// Pixels in Theme.warn's amber, the color of a crashed tab's mark, in `rows` of a shot.
fn amber(shot: &Shot, rows: std::ops::Range<usize>, cols: std::ops::Range<usize>) -> usize {
    rows.flat_map(|y| cols.clone().map(move |x| (x, y)))
        .filter(|&(x, y)| {
            // Amber, even where antialiasing mixes it with the dark strip.
            let p = shot.at(x, y);
            let (r, g, b) = (i32::from(p.r), i32::from(p.g), i32::from(p.b));
            r > 110 && g > 70 && g < r && g > b + 20 && b < r / 2
        })
        .count()
}

#[test]
fn problems_show_as_notices_and_a_crashed_tab_is_marked() {
    use super::problems::{self, crash_text, unreadable_notice};
    use crate::storage::Unreadable;
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let tab = |title: &str, r, g, b| TabData {
        title: title.into(),
        page: Page::Web,
        favicon: site_icon(r, g, b),
        ..Default::default()
    };
    let crashed = TabData {
        discarded: true,
        crashed: true,
        ..tab("Lo-fi radio - YouTube", 255, 0, 51)
    };
    let tabs = Rc::new(VecModel::from(vec![
        tab("GitHub", 66, 133, 244),
        crashed.clone(),
        tab("Tachyon", 120, 120, 120),
    ]));
    ui.set_tabs(ModelRc::from(tabs.clone()));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    ui.show().unwrap();
    let size = (1100., 560.);
    // The strip is the top of the window; the crashed tab is the second.
    let strip = |shot: &Shot| amber(shot, 0..40, 0..700);
    let marked = draw(&window, 1., size);
    tabs.set_row_data(
        1,
        TabData {
            crashed: false,
            ..crashed.clone()
        },
    );
    let plain = draw(&window, 1., size);
    assert!(
        strip(&marked) > 20,
        "the crashed tab shows the warning mark"
    );
    assert_eq!(strip(&plain), 0, "no mark once it loads again");
    tabs.set_row_data(1, crashed);

    let folder = PathBuf::from(r"C:\Users\Me\AppData\Local\Tachyon");
    let broken = |what, name: &str| Unreadable {
        what,
        path: folder.join(name),
        error: "EOF while parsing a list at line 812 column 0".into(),
        moved: Ok(folder.join(format!("{name}.broken"))),
    };
    let (unreadable, _) = unreadable_notice(&[
        broken("bookmarks", "bookmarks.json"),
        broken("history", "history.json"),
    ]);
    let notice = |id, text: &str, details| NoticeData {
        id,
        text: text.into(),
        details,
        ..Default::default()
    };
    ui.set_notices(ModelRc::new(VecModel::from(vec![
        notice(1, &notices::on_screen(&unreadable), true),
        notice(
            2,
            "Tachyon could not save your bookmarks and settings. It tries again with the next \
             change.",
            true,
        ),
        notice(3, problems::NO_MCP_SERVER, true),
        notice(4, problems::NO_EXTENSIONS, true),
        notice(5, &crash_text(Some("youtube.com"), true), false),
    ])));
    let shot = draw(&window, 1., size);
    shot.save(dump.as_deref(), "problems-notices");
    // Five rows stack under the toolbar; the page starts below them.
    let covered = (0..560)
        .filter(|&y| shot.at(1090, y) != marked.at(1090, y))
        .count();
    assert!(covered > 5 * 40, "five notices take {covered} px");
    draw(&window, 1.5, size).save(dump.as_deref(), "problems-notices-150");
    draw(&window, 1., (720., 640.)).save(dump.as_deref(), "problems-notices-narrow");
}

#[test]
fn settings_say_when_the_mcp_port_was_busy() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Settings".into(),
        url: "tachyon://settings".into(),
        page: Page::Settings,
        ..Default::default()
    }])));
    ui.set_settings(SettingsData {
        mcp_host: "127.0.0.1".into(),
        mcp_enabled: true,
        mcp_port: 9340,
        ..Default::default()
    });
    ui.set_mcp_url("http://127.0.0.1:51234/mcp/0123456789abcdef".into());
    ui.set_settings_section(3);
    ui.set_page(Page::Settings);
    ui.show().unwrap();
    let size = (1024., 820.);
    let plain = draw(&window, 1., size);
    ui.set_mcp_port_note("Port 9340 was in use, so Tachyon uses 51234 until it restarts".into());
    let shot = draw(&window, 1., size);
    shot.save(dump.as_deref(), "settings-mcp-port-busy");
    let note = amber(&shot, 0..820, 0..1024);
    assert!(
        note > amber(&plain, 0..820, 0..1024) + 50,
        "the note is drawn in the warning color"
    );
}

#[test]
fn many_tabs_shrink_to_icons_and_stop_before_the_new_tab_button() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let icon = site_icon(255, 0, 51);
    // A pinned tab and 40 of the user's tabs at 960px: even at Chrome's narrowest only 28 fit.
    let tabs: Vec<TabData> = (0..41)
        .map(|i| TabData {
            title: format!("Tab {i}").into(),
            page: Page::Web,
            favicon: icon.clone(),
            pinned: i == 0,
            ..Default::default()
        })
        .collect();
    ui.set_tabs(ModelRc::new(VecModel::from(tabs)));
    ui.set_pinned_count(1);
    ui.set_active_tab(20);
    tab_drag::connect(&ui);
    ui.show().unwrap();
    let render = || draw(&window, 1.0, (960., 540.));
    let shot = render();
    shot.save(dump.as_deref(), "many-tabs");

    // The background tabs keep 24px slots, just their icons; the active one keeps 76px, room for
    // its icon and close button. Its body is the only black on the strip.
    let red = |p: Rgb8Pixel| p.r > 200 && p.g < 80;
    let black = Rgb8Pixel { r: 0, g: 0, b: 0 };
    let body: Vec<usize> = (0..960).filter(|&x| shot.at(x, 10) == black).collect();
    assert!(
        (66..=70).contains(&body.len()),
        "active tab body {} px wide",
        body.len()
    );
    // Its slot starts after the pinned tab's 44px and 19 slots of 24px; the body 3px in.
    assert!(
        (508..=509).contains(&body[0]),
        "active tab body starts at {}",
        body[0]
    );
    let icons = (0..body[0])
        .filter(|&x| red(shot.at(x, 19)) && !red(shot.at(x - 1, 19)))
        .count();
    assert_eq!(
        icons, 20,
        "the pinned tab and 19 narrow tabs show their icons"
    );
    assert!(
        (body[0]..body[0] + 70).any(|x| red(shot.at(x, 19))),
        "the active tab shows its icon"
    );

    // The tabs that do not fit stay out whole: nothing reaches under "+" or the caption buttons,
    // and "+" sits right after the row.
    let row_end = 960 - 138 - 48;
    assert!((row_end..960).all(|x| !red(shot.at(x, 19))));
    let last = (0..row_end).rev().find(|&x| red(shot.at(x, 19))).unwrap();
    assert!(last > row_end - 24, "the row runs up to its end");
    let frame = shot.at(30, 1);
    assert!(
        (row_end + 10..row_end + 24).any(|x| shot.at(x, 19) != frame),
        "+ shows"
    );

    // The active tab moves by its narrow neighbours' slots.
    let moved = Rc::new(Cell::new(None));
    ui.on_move_tab({
        let moved = moved.clone();
        move |i, j| moved.set(Some((i, j)))
    });
    let drag = |by: f32| {
        let button = PointerEventButton::Left;
        let from = LogicalPosition::new(body[0] as f32 + 20.0, 20.);
        let to = LogicalPosition::new(from.x + by, 20.);
        window.dispatch_event(WindowEvent::PointerMoved { position: from });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: from,
            button,
        });
        window.dispatch_event(WindowEvent::PointerMoved { position: to });
        let held = render();
        window.dispatch_event(WindowEvent::PointerReleased {
            position: to,
            button,
        });
        ui.invoke_end_tab_drag();
        render();
        (moved.take(), held)
    };
    assert_eq!(drag(26.).0, Some((20, 21)));
    assert_eq!(drag(-50.).0, Some((20, 18)));
    // Held over the caption buttons, it stops at the last slot that fits.
    let (to_end, held) = drag(300.);
    assert_eq!(to_end, Some((20, 28)));
    assert!((row_end..960).all(|x| !red(held.at(x, 19))));
}

#[test]
fn agent_groups_fold_to_icons_behind_their_chip() {
    use agent_groups::Lane::{Free, Group, Pinned};
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    tab_drag::connect(&ui);
    let icon = site_icon(255, 0, 51);
    let label = "YouTube stats";
    // A pinned tab, two of the user's tabs, and one agent's group of three, laid out as
    // App::refresh_tabs lays them out. A group without a label has no chip slot.
    let show = |open: bool, active: i32, label: &str| {
        let lanes = [Pinned, Free, Free, Group("a"), Group("a"), Group("a")];
        let chip = if label.is_empty() {
            0.0
        } else {
            ui.set_chip_probe(label.into());
            ui.get_chip_probe_width().ceil() + agent_groups::CHIP_EXTRA
        };
        let (slots, totals) = agent_groups::slots(&lanes, |_| open, |_| chip);
        let rows: Vec<TabData> = lanes
            .iter()
            .zip(slots)
            .enumerate()
            .map(|(i, (lane, s))| TabData {
                title: format!("Tab {i}").into(),
                page: Page::Web,
                favicon: icon.clone(),
                pinned: *lane == Pinned,
                agent: s.grouped,
                agent_summary: if s.grouped {
                    "Codex is watching   YouTube stats".into()
                } else {
                    SharedString::new()
                },
                agent_detail: "Muted   Opened 2 min ago   Right-click to stop".into(),
                grouped: s.grouped,
                group_id: if s.grouped { 1 } else { 0 },
                group_start: s.group_start,
                group_label: if s.group_start {
                    label.into()
                } else {
                    SharedString::new()
                },
                group_first: s.group_first as i32,
                group_last: s.group_last as i32,
                folded: s.folded,
                icons_before: s.icons_before as i32,
                lead: s.lead,
                chip_w: s.chip_w,
                // Agent tabs open muted; the group's last one plays sound, and so does the user's
                // pinned tab.
                muted: s.grouped,
                audible: i == 0 || i == 5,
                ..Default::default()
            })
            .collect();
        ui.set_tabs(ModelRc::new(VecModel::from(rows)));
        ui.set_pinned_count(1);
        ui.set_active_tab(active);
        ui.set_folded_count(totals.folded as i32);
        ui.set_chips_width(totals.chips);
        chip
    };
    let chip = show(false, 0, label);
    assert!(
        chip > agent_groups::CHIP_EXTRA + 40.0,
        "the label is measured"
    );
    ui.show().unwrap();
    let render = || draw(&window, 1.0, (960., 540.));
    let folded = render();
    folded.save(dump.as_deref(), "agent-groups-folded");

    // The chip is the first purple on the row through its middle; the band starts 4px before it,
    // and the user's tabs end 3px before that.
    let purple = |p: Rgb8Pixel| p.r > 100 && p.r < 150 && p.g < 80 && p.b > 200;
    let chip_x = (0..960)
        .find(|&x| purple(folded.at(x, 19)))
        .expect("the chip shows") as f32;
    let free_end = chip_x - 7.0;
    let normal_w = (free_end - 49.0) / 2.0;
    let frame = folded.at(30, 1);
    let band = Rgb8Pixel {
        r: 0x14,
        g: 0x0d,
        b: 0x1f,
    };
    assert_eq!(folded.at(chip_x as usize + 2, 33), band);
    // The user's tabs keep the line between them, but none comes before the group.
    let near = |x: f32| (x as usize - 2)..=(x as usize + 2);
    assert!(near(48.0 + normal_w).any(|x| folded.at(x, 19) != frame));
    assert!(near(free_end - 1.0).all(|x| folded.at(x, 19) == frame));
    // Folded, the group's tabs take icon slots.
    let first_icon = free_end + chip + 22.0;
    assert_eq!(folded.at((first_icon + 3.0 * 44.0) as usize, 33), frame);
    // Agent tabs show their site's icon, muted or playing; the user's pinned tab, playing sound,
    // shows the speaker in its icon's place.
    let site = |from: f32, to: f32| {
        (from as usize..to as usize).any(|x| {
            (12..26).any(|y| {
                let p = folded.at(x, y);
                p.r > 200 && p.g < 60 && p.b < 100
            })
        })
    };
    for i in 0..3 {
        let x = first_icon + i as f32 * 44.0;
        assert!(site(x - 2.0, x + 3.0), "agent tab {i} shows its site icon");
    }
    assert!(
        !site(4.0, 46.0),
        "a user's tab playing sound shows the speaker"
    );
    // A tab from another window lands before the group or after it, never inside it.
    let arrival = |x: f32| {
        let held = TabData {
            title: "Held".into(),
            ..Default::default()
        };
        tab_drag::arrival_at(&ui, x, 20., &held)
    };
    assert_eq!(arrival(free_end), Some(3));
    assert_eq!(arrival(800.), Some(6));
    for k in 0..3 {
        let at = arrival(first_icon + k as f32 * 44.0);
        assert!(
            matches!(at, Some(3 | 6)),
            "over icon {k} it lands at {at:?}"
        );
    }

    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(first_icon, 19.),
    });
    let hover = render();
    hover.save(dump.as_deref(), "agent-activity");
    assert!(
        (36..78).any(|y| (160..850).any(|x| hover.at(x, y) != folded.at(x, y))),
        "hover shows agent activity in the toolbar"
    );
    let toggled = Rc::new(Cell::new(None));
    ui.on_toggle_group({
        let toggled = toggled.clone();
        move |i| toggled.set(Some(i))
    });
    let menu = Rc::new(Cell::new(None));
    ui.on_group_context_menu({
        let menu = menu.clone();
        move |i| menu.set(Some(i))
    });
    press(&window, chip_x + 10.0, 19.0);
    assert_eq!(toggled.take(), Some(3));
    click(&window, chip_x + 10.0, 19.0, PointerEventButton::Right);
    assert_eq!((menu.take(), toggled.take()), (Some(3), None));

    // A group's tab moves within its group or out of it, to the left of the user's second tab;
    // a user's tab passes the group whole.
    let moved = Rc::new(Cell::new(None));
    ui.on_move_tab({
        let moved = moved.clone();
        move |i, j| moved.set(Some((i, j)))
    });
    let drag = |from: f32, to: f32| {
        let button = PointerEventButton::Left;
        let at = |x| LogicalPosition::new(x, 20.);
        window.dispatch_event(WindowEvent::PointerMoved { position: at(from) });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: at(from),
            button,
        });
        window.dispatch_event(WindowEvent::PointerMoved { position: at(to) });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: at(to),
            button,
        });
        ui.invoke_end_tab_drag();
        render();
        moved.take()
    };
    assert_eq!(drag(first_icon, first_icon + 50.0), Some((3, 4)));
    assert_eq!(drag(first_icon, first_icon + 200.0), Some((3, 5)));
    assert_eq!(drag(first_icon, first_icon - 200.0), Some((3, 2)));
    assert_eq!(drag(49.0 + normal_w / 2.0, 900.0), Some((1, 5)));

    show(false, 4, label);
    render().save(dump.as_deref(), "agent-groups-active");
    show(true, 0, label);
    let open = render();
    open.save(dump.as_deref(), "agent-groups-open");
    // Open, the group's tabs take full slots, so its band reaches further.
    let tinted = |shot: &Shot| (0..960).filter(|&x| shot.at(x, 33) == band).count();
    assert!(tinted(&open) > tinted(&folded) + 150);

    // An agent that cleared its label keeps its band, with no chip in front of it.
    show(true, 0, "");
    let bare = render();
    bare.save(dump.as_deref(), "agent-groups-unlabeled");
    assert!((0..960).all(|x| !purple(bare.at(x, 19))), "no chip");
    assert!(tinted(&bare) > tinted(&folded));
}

#[test]
fn agent_group_sits_among_the_users_tabs_and_tabs_pass_it_whole() {
    use agent_groups::Lane::{Free, Group, Pinned};
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    tab_drag::connect(&ui);
    let label = "Book a table";
    ui.set_chip_probe(label.into());
    let chip = ui.get_chip_probe_width().ceil() + agent_groups::CHIP_EXTRA;
    // A pinned tab, one of the user's tabs, an agent's group of two, and two more of the user's tabs
    // opened after it, the first of them on screen.
    let lanes = [Pinned, Free, Group("a"), Group("a"), Free, Free];
    let titles = ["", "Docs", "Table for two", "Opening hours", "Mail", "News"];
    let colors = [
        (255, 0, 51),
        (66, 133, 244),
        (52, 168, 83),
        (251, 188, 5),
        (234, 67, 53),
        (16, 163, 127),
    ];
    let (slots, totals) = agent_groups::slots(&lanes, |_| true, |_| chip);
    let rows: Vec<TabData> = lanes
        .iter()
        .zip(slots)
        .enumerate()
        .map(|(i, (lane, s))| TabData {
            title: titles[i].into(),
            page: Page::Web,
            favicon: site_icon(colors[i].0, colors[i].1, colors[i].2),
            pinned: *lane == Pinned,
            agent: s.grouped,
            grouped: s.grouped,
            group_id: if s.grouped { 1 } else { 0 },
            group_start: s.group_start,
            group_label: if s.group_start {
                label.into()
            } else {
                SharedString::new()
            },
            group_first: s.group_first as i32,
            group_last: s.group_last as i32,
            folded: s.folded,
            icons_before: s.icons_before as i32,
            lead: s.lead,
            chip_w: s.chip_w,
            ..Default::default()
        })
        .collect();
    ui.set_tabs(ModelRc::new(VecModel::from(rows)));
    ui.set_pinned_count(1);
    ui.set_active_tab(4);
    ui.set_folded_count(totals.folded as i32);
    ui.set_chips_width(totals.chips);
    ui.show().unwrap();
    let render = || draw(&window, 1.0, (1280., 400.));
    render().save(dump.as_deref(), "agent-group-among-tabs");

    let moved = Rc::new(Cell::new(None));
    ui.on_move_tab({
        let moved = moved.clone();
        move |i, j| moved.set(Some((i, j)))
    });
    // Drags tab `i` by `by`, draws it held there, and drops it.
    let drag = |i: i32, by: f32, name: &str| {
        let button = PointerEventButton::Left;
        let from = LogicalPosition::new(ui.invoke_tab_slot_x(i) + 40.0, 20.);
        let to = LogicalPosition::new(from.x + by, 20.);
        window.dispatch_event(WindowEvent::PointerMoved { position: from });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: from,
            button,
        });
        window.dispatch_event(WindowEvent::PointerMoved { position: to });
        render().save(dump.as_deref(), name);
        window.dispatch_event(WindowEvent::PointerReleased {
            position: to,
            button,
        });
        ui.invoke_end_tab_drag();
        render();
        moved.take()
    };
    // The user's last tab, held over the group's first tab, goes before the group, chip and all.
    let over_group = ui.invoke_tab_slot_x(2) - ui.invoke_tab_slot_x(5);
    assert_eq!(drag(5, over_group, "tab-passing-group"), Some((5, 2)));
    // Held over the group's second tab, it goes after the group, never between its tabs.
    let into_group = ui.invoke_tab_slot_x(3) - ui.invoke_tab_slot_x(5);
    assert!(matches!(
        drag(5, into_group, "tab-held-over-group"),
        Some((5, 4)) | None
    ));
    // The group's second tab, dragged onto the user's first tab, leaves the group.
    let out = ui.invoke_tab_slot_x(1) - ui.invoke_tab_slot_x(3);
    assert_eq!(drag(3, out, "agent-tab-leaving-group"), Some((3, 1)));
}

#[test]
fn tabs_slide_to_their_new_places_then_rest() {
    let (screen, dump) = setup();
    let (ui, window) = screen.animated_window();
    let colors = [(66, 133, 244), (234, 67, 53), (52, 168, 83)];
    let rows: Vec<TabData> = colors
        .iter()
        .enumerate()
        .map(|(i, &(r, g, b))| TabData {
            id: i as i32 + 1,
            title: format!("Tab {i}").into(),
            page: Page::Web,
            favicon: site_icon(r, g, b),
            ..Default::default()
        })
        .collect();
    let model = Rc::new(VecModel::from(rows));
    ui.set_tabs(ModelRc::from(model.clone()));
    ui.set_active_tab(0);
    ui.show().unwrap();
    // Draws the window and saves the frame as `name`.
    let render = |width: f32, name: &str| {
        let shot = draw(&window, 1.0, (width, 300.));
        shot.save(dump.as_deref(), name);
        shot
    };
    // Where the green tab's icon starts on the strip.
    let green = |shot: &Shot| {
        (0..shot.width)
            .find(|&x| {
                let p = shot.at(x, 19);
                p.g > 140 && p.r < 90 && p.b < 110
            })
            .expect("the green tab shows") as f32
    };
    let before = green(&render(960., "tab-slide-0-before"));
    let pitch = ui.invoke_tab_slot_x(2) - ui.invoke_tab_slot_x(1);
    let advance = |ms| screen.now.set(screen.now.get() + Duration::from_millis(ms));

    // The middle tab closes the way Rust takes it out: the green tab slides into its place.
    ui.invoke_slide_tabs();
    model.remove(1);
    let start = green(&render(960., "tab-slide-1-closed"));
    advance(60);
    let middle = green(&render(960., "tab-slide-2-60ms"));
    advance(400);
    let end = green(&render(960., "tab-slide-3-settled"));
    assert!((start - before).abs() < 2.0, "it starts where it was");
    assert!(end < middle && middle < start, "{start} > {middle} > {end}");
    assert!(
        (end - (before - pitch)).abs() < 2.0,
        "it ends one slot to the left: {before} - {pitch} = {end}"
    );
    let inset = end - ui.invoke_tab_slot_x(1);

    // At rest nothing slides: a narrower window, with narrower tabs, puts them in place at once.
    advance(400);
    let narrow = green(&render(560., "tab-slide-4-resized"));
    let slot = ui.invoke_tab_slot_x(1);
    assert!(slot + 1.0 < end - inset, "the tabs got narrower: {slot}");
    assert!(
        (narrow - (slot + inset)).abs() < 2.0,
        "{narrow} at once, slot at {slot}"
    );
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
    ui.set_can_go_back(true);
    ui.set_can_go_forward(true);
    let direction = Rc::new(Cell::new(None));
    ui.on_navigation_menu({
        let direction = direction.clone();
        move |forward| direction.set(Some(forward))
    });
    draw(&browser, 1.0, (WIDTH, HEIGHT));
    for (x, forward) in [(24., false), (58., true)] {
        click(&browser, x, toolbar_middle, PointerEventButton::Right);
        assert_eq!(direction.take(), Some(forward));
    }
    ui.set_can_go_back(false);
    ui.set_can_go_forward(false);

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
    let main = open(&windows, main_menu_entries(true, true, false, true));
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
    let off = open(&windows, main_menu_entries(false, false, true, false));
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

    let agent_menu = open(
        &windows,
        tab_menu_entries(&TabMenu {
            can_keep: true,
            agent_busy: true,
            agent_tabs: 2,
            muted: true,
            ..Default::default()
        }),
    );
    agent_menu.draw(1.0).save(dump.as_deref(), "agent-controls");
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
    let history = serde_json::json!({
        "currentIndex": 3,
        "entries": [
            {"id": 2, "title": "", "url": "https://www.rust-lang.org/"},
            {"id": 9, "title": "Learn Rust"},
            {"id": 12, "title": "The Rust Programming Language"},
            {"id": 17, "title": "Getting Started"},
            {"id": 25, "title": "Installation"},
            {"id": 31, "title": "Learn Rust"}
        ]
    });
    for (forward, expected, name) in [
        (false, vec![17, 12, 9, 2], "back"),
        (true, vec![17, 25, 31], "forward"),
    ] {
        let rows = menu::navigation_entries(&history, forward);
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), expected);
        assert!(!rows[0].enabled && rows[1..].iter().all(|r| r.enabled));
        if !forward {
            assert_eq!(rows[3].label, "https://www.rust-lang.org/");
        }
        let history_menu = open(&windows, rows);
        history_menu.hover_line(2);
        history_menu.draw(1.0).save(dump.as_deref(), name);
    }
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

/// Runs `f` with a modifier key held down, as the window sees it.
fn holding(window: &MinimalSoftwareWindow, modifier: Key, f: impl FnOnce()) {
    let text = SharedString::from(modifier);
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    f();
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

/// Keys typed in the browser's own UI go through the same shortcut table as keys in a page;
/// Enter with a modifier takes the address elsewhere; everything else is typed as usual.
#[test]
fn ui_keys_reach_the_shortcut_table() {
    let (screen, _dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    let ran = Rc::new(RefCell::new(Vec::new()));
    ui.on_shortcut_key({
        let ran = ran.clone();
        move |text, ctrl, shift, alt, _repeat| {
            let shortcut = shortcuts::from_slint_key(&text, Modifiers { ctrl, shift, alt });
            ran.borrow_mut().extend(shortcut);
            shortcut.is_some()
        }
    });
    let navigated = Rc::new(RefCell::new(Vec::new()));
    ui.on_navigate({
        let navigated = navigated.clone();
        move |text| {
            navigated
                .borrow_mut()
                .push((text.to_string(), false, false, false))
        }
    });
    ui.on_navigate_with({
        let navigated = navigated.clone();
        move |text, ctrl, shift, alt| {
            navigated
                .borrow_mut()
                .push((text.to_string(), ctrl, shift, alt))
        }
    });
    ui.show().unwrap();
    draw(&window, 1.0, (960., 540.));
    ui.invoke_focus_address();

    for c in ["r", "u", "s", "t"] {
        key(&window, c);
    }
    assert_eq!(ui.get_address(), "rust", "typing goes into the address bar");
    assert!(ran.borrow().is_empty());

    holding(&window, Key::Control, || key(&window, "t"));
    holding(&window, Key::Control, || {
        holding(&window, Key::Shift, || key(&window, Key::PageDown))
    });
    holding(&window, Key::Alt, || key(&window, Key::LeftArrow));
    key(&window, Key::F5);
    assert_eq!(
        *ran.borrow(),
        [
            Shortcut::NewTab,
            Shortcut::MoveTabRight,
            Shortcut::Back,
            Shortcut::Reload
        ]
    );
    assert_eq!(ui.get_address(), "rust", "a shortcut types nothing");

    holding(&window, Key::Control, || key(&window, Key::Return));
    holding(&window, Key::Alt, || key(&window, Key::Return));
    holding(&window, Key::Shift, || key(&window, Key::Return));
    key(&window, Key::Return);
    let rust = |ctrl, shift, alt| ("rust".to_string(), ctrl, shift, alt);
    assert_eq!(
        *navigated.borrow(),
        [
            rust(true, false, false),
            rust(false, false, true),
            rust(false, true, false),
            rust(false, false, false)
        ]
    );
}

#[test]
#[cfg(windows)]
fn bookmarks_load_only_for_visible_lists_and_share_icons_across_windows() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: dir.path().into(),
    };
    let mut saved = Bookmarks::load(&paths.bookmarks(), &mut Vec::new());
    saved.add("https://a.test/", "Nested", "Folder/Sub");
    saved.add("https://b.test/", "Bar", "");
    saved.add("https://c.test/", "Other", OTHER_FOLDER);
    saved.save_if_dirty().unwrap();
    let mut app = App::new(
        AppWindow::new().unwrap(),
        paths,
        None,
        (Config::default(), Vec::new()),
        Horizon::default(),
        false,
    );
    assert_eq!(app.models.bookmarks.row_count(), 0);
    assert_eq!(app.models.bar.row_count(), 0);
    app.toggle_bookmarks_bar();
    assert_eq!(app.models.bar.row_count(), 2);
    assert!(app.models.bar.row_data(0).unwrap().folder);
    assert_eq!(app.models.bar.row_data(1).unwrap().index, 1);
    assert_eq!(app.ui.get_other_folder(), OTHER_FOLDER);
    assert_eq!(app.models.bookmarks.row_count(), 0);

    app.show_page(Page::Bookmarks);
    let other = AppWindow::new().unwrap();
    app.init_window_ui(&other);
    other.set_page(Page::Bookmarks);
    app.parked.push(WindowSlot::new(2, other.clone_strong()));
    assert_eq!(other.get_bookmark_items().row_count(), 3);
    let icon = || {
        other
            .get_bookmark_items()
            .row_data(0)
            .unwrap()
            .favicon
            .size()
            .width
    };
    assert_eq!(icon(), 0);
    app.favicons
        .borrow_mut()
        .store("https://a.test/", include_bytes!("../../assets/icon.png"))
        .unwrap();
    assert_eq!(icon(), 256);
    assert_eq!(
        app.models
            .bookmarks
            .row_data(0)
            .unwrap()
            .favicon
            .size()
            .width,
        0
    );

    app.activate(0);
    assert_eq!(other.get_bookmark_items().row_count(), 3);
    app.enter(2);
    app.drop_window();
    assert_eq!(app.models.bookmarks.row_count(), 0);
    app.toggle_bookmarks_bar();
    assert_eq!(app.models.bar.row_count(), 0);
    assert!(app.ui.get_other_folder().is_empty());
}

#[test]
#[cfg(windows)]
fn selecting_an_agent_tab_wakes_it_without_taking_over() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(
        AppWindow::new().unwrap(),
        Paths {
            root: dir.path().into(),
        },
        None,
        (Config::default(), Vec::new()),
        Horizon::default(),
        false,
    );
    let sleeper = |app: &mut App| {
        let owner = mcp::agent::Identity::new("test", "Agent", "");
        let i = app.insert_agent_tab("https://example.test/".into(), owner, None);
        let tab = &mut app.tabs[i];
        tab.suspended = true;
        tab.muted = true;
        (i, tab.id)
    };
    let viewed = |app: &App, i: usize| {
        assert!(!app.tabs[i].work.important);
        assert!(!app.tabs[i].suspended);
    };
    let taken = |app: &App, i: usize| {
        assert!(app.tabs[i].work.important);
        assert!(!app.tabs[i].suspended);
    };
    let (i, id) = sleeper(&mut app);
    app.handle_ui(UiEvent::SwitchToTab(id));
    assert_eq!(app.active, i);
    viewed(&app, i);
    let (i, id) = sleeper(&mut app);
    app.tab_menu_picked(id, TabAction::Mute);
    assert!(!app.tabs[i].muted);
    viewed(&app, i);
    let (i, id) = sleeper(&mut app);
    app.tab_menu_picked(id, TabAction::Reload);
    taken(&app, i);
    assert_eq!(app.tabs[i].work.takeover_reason, Some("user_navigation"));
    let (i, _) = sleeper(&mut app);
    app.handle_ui(UiEvent::SelectTab(i));
    viewed(&app, i);
    let (i, _) = sleeper(&mut app);
    app.run_shortcut(Shortcut::NextTab);
    viewed(&app, i);
    let (i, _) = sleeper(&mut app);
    app.activate_for(i, ResumeCause::Agent);
    assert!(!app.tabs[i].work.important);
    let (_, id) = sleeper(&mut app);
    app.run_shortcut(Shortcut::CloseTab);
    assert_eq!(app.tabs[app.active].id, id);
    viewed(&app, app.active);
    // Alt+Enter and View Source open the user's own tab and leave the agent's tab untouched.
    let enter = |text: &str, ctrl, alt| UiEvent::NavigateWith {
        text: text.into(),
        ctrl,
        shift: false,
        alt,
    };
    let beside = |app: &mut App, open: &dyn Fn(&mut App)| {
        let (i, id) = sleeper(app);
        app.activate_for(i, ResumeCause::Agent);
        open(app);
        assert_ne!(app.tabs[app.active].id, id);
        assert!(app.tabs[app.active].work.important);
        let i = app.index_of(id).unwrap();
        assert!(!app.tabs[i].work.important);
        i
    };
    beside(&mut app, &|app| app.run_shortcut(Shortcut::ViewSource));
    let i = beside(&mut app, &|app| {
        app.handle_ui(enter("https://example.test/next", false, true))
    });
    // Ctrl+Enter stays in the tab.
    app.activate_for(i, ResumeCause::Agent);
    app.handle_ui(enter("example", true, false));
    taken(&app, i);
}

#[test]
#[cfg(windows)]
fn tabs_open_close_and_move_as_in_chrome() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(
        AppWindow::new().unwrap(),
        Paths {
            root: dir.path().into(),
        },
        None,
        (Config::default(), Vec::new()),
        Horizon::default(),
        false,
    );
    // The new tab the window starts with, and two more of the user's tabs; the first is on screen.
    app.push_tab("https://example.test/2".into(), String::new());
    app.push_tab("https://example.test/3".into(), String::new());
    app.activate(0);
    let first = app.tabs[0].id;

    // Ctrl+T opens at the end; closed right away, it hands back to the tab it came from.
    app.run_shortcut(Shortcut::NewTab);
    assert_eq!(app.active, 3);
    app.run_shortcut(Shortcut::CloseTab);
    assert_eq!(app.tabs[app.active].id, first);
    // Once the user went to another tab, it hands over to its neighbour instead.
    app.run_shortcut(Shortcut::NewTab);
    app.handle_ui(UiEvent::SelectTab(1));
    app.handle_ui(UiEvent::SelectTab(3));
    app.run_shortcut(Shortcut::CloseTab);
    assert_eq!(app.active, 2);

    // Links opened in the background line up after their tab in the order they were opened,
    // and closing one of them hands over to the next.
    app.handle_ui(UiEvent::SelectTab(0));
    for n in 1..=3 {
        let url = format!("https://example.test/link{n}");
        app.handle_ui(UiEvent::OpenUrlNewTab(url, true));
    }
    let urls: Vec<&str> = app.tabs[1..4].iter().map(|t| t.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://example.test/link1",
            "https://example.test/link2",
            "https://example.test/link3"
        ]
    );
    app.handle_ui(UiEvent::SelectTab(2));
    app.run_shortcut(Shortcut::CloseTab);
    assert_eq!(app.tabs[app.active].url, "https://example.test/link3");

    // An agent's group opens at the end of the strip and stays there: The user's next tab opens
    // after it, and the agent's next tab joins it.
    let who = mcp::agent::Identity::new("test", "Agent", "Testing");
    let a = app.insert_agent_tab("https://example.test/a".into(), who.clone(), None);
    assert_eq!(a, app.tabs.len() - 1);
    let a_id = app.tabs[a].id;
    app.run_shortcut(Shortcut::NewTab);
    let mine = app.tabs[app.active].id;
    let b = app.insert_agent_tab("https://example.test/b".into(), who.clone(), None);
    assert_eq!(b, a + 1);
    let b_id = app.tabs[b].id;
    assert_eq!(app.tabs.last().map(|t| t.id), Some(mine));

    // The user's tab never lands inside the group; in front of it, it does.
    let last = app.tabs.len() - 1;
    app.handle_ui(UiEvent::MoveTab(last, b));
    assert_eq!(app.tabs.last().map(|t| t.id), Some(mine));
    app.handle_ui(UiEvent::MoveTab(last, a));
    assert_eq!(app.index_of(mine), Some(a));

    // The agent's tab dragged out of its group stays the agent's, drawn as a plain tab; dragged
    // back beside the group, it joins it again.
    let key = app.tabs[app.index_of(b_id).unwrap()].group.clone();
    app.handle_ui(UiEvent::MoveTab(app.index_of(b_id).unwrap(), 0));
    assert!(app.tabs[0].agent && app.tabs[0].loose && app.tabs[0].lane() == Lane::Free);
    assert!(!app.tabs[0].work.important);
    let at = app.index_of(a_id).unwrap();
    assert_eq!(app.run_of(&key), Some(at..at + 1));
    app.handle_ui(UiEvent::MoveTab(0, at));
    assert!(!app.tabs[app.index_of(b_id).unwrap()].loose);
    assert_eq!(app.run_of(&key).map(|run| run.len()), Some(2));

    // Closing a group's tab brings up the group's next one.
    app.activate(app.index_of(a_id).unwrap());
    app.run_shortcut(Shortcut::CloseTab);
    assert_eq!(app.tabs[app.active].id, b_id);
}

#[test]
#[cfg(windows)]
fn agent_closes_keep_tabs_user_used_and_never_quit_the_browser() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(
        AppWindow::new().unwrap(),
        Paths {
            root: dir.path().into(),
        },
        None,
        (Config::default(), Vec::new()),
        Horizon::default(),
        false,
    );
    let who = mcp::agent::Identity::new("test", "Agent", "");
    let open = |app: &mut App| {
        let i = app.insert_agent_tab("https://example.test/".into(), who.clone(), None);
        app.tabs[i].id
    };
    let run = |app: &mut App, call| {
        let (sender, replies) = std::sync::mpsc::channel();
        app.run_mcp_call(call, McpAnswer { sender });
        match replies.try_recv() {
            Ok(result) => result,
            _ => panic!("a close answers at once"),
        }
    };
    let close = |app: &mut App, tab, force| {
        let call = mcp::Call::As(who.clone(), Box::new(mcp::Call::CloseTab { tab, force }));
        run(app, call)
    };
    // The user keeps the tab between the agent opening and closing it.
    let kept = open(&mut app);
    app.tab_menu_picked(kept, TabAction::KeepTab);
    assert_eq!(
        close(&mut app, kept, false).unwrap_err(),
        agent::CONFIRM_CLOSE
    );
    assert!(app.index_of(kept).is_some());
    assert_eq!(close(&mut app, kept, true).unwrap()["closed"], kept);
    assert!(app.index_of(kept).is_none());

    // The agent's own last tab closes, but the window stays with a blank tab.
    let last = open(&mut app);
    while app.tabs.len() > 1 {
        let other = app.tabs.iter().position(|t| t.id != last).unwrap();
        app.close_tab(other);
    }
    assert_eq!(close(&mut app, last, false).unwrap()["closed"], last);
    assert!(!app.forget_session, "an agent close must not quit Tachyon");
    assert_eq!(app.tabs.len(), 1);
    assert!(!app.tabs[0].agent && app.tabs[0].id != last);

    // Cleanup closes the agent's tab itself, not the blank tab it adds.
    let swept = open(&mut app);
    app.close_tab(app.tabs.iter().position(|t| t.id != swept).unwrap());
    let cleanup = mcp::Call::Agent(mcp::agent::Command {
        who: who.clone(),
        tab: None,
        generation: None,
        include_notices: false,
        op: mcp::agent::Op::Cleanup(Default::default()),
    });
    assert_eq!(
        {
            let mut preview = cleanup.clone();
            let mcp::Call::Agent(cmd) = &mut preview else {
                unreachable!()
            };
            cmd.op = mcp::agent::Op::Cleanup(mcp::agent::CleanupOptions {
                preview: true,
                ..Default::default()
            });
            let plan = run(&mut app, preview).unwrap();
            assert_eq!(plan["would_close"], serde_json::json!([swept]));
            assert!(app.index_of(swept).is_some());
            run(&mut app, cleanup).unwrap()["closed"].clone()
        },
        serde_json::json!([swept])
    );
    assert!(!app.forget_session, "cleanup must not quit Tachyon");
    assert_eq!(app.tabs.len(), 1);
    assert!(!app.tabs[0].agent && app.tabs[0].id != swept);
}

#[test]
#[cfg(windows)]
fn agent_tabs_come_back_in_place_to_their_agents_after_any_restart() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let start = |restore_session, live_restart| {
        App::new(
            AppWindow::new().unwrap(),
            Paths {
                root: dir.path().into(),
            },
            None,
            (
                Config {
                    restore_session,
                    ..Config::default()
                },
                Vec::new(),
            ),
            Horizon::default(),
            live_restart,
        )
    };
    let research = mcp::agent::Identity::new("restart-one", "Agent", "Research");
    let other = mcp::agent::Identity::new("restart-two", "Agent", "");
    let mut app = start(true, false);
    let opener = app.insert_agent_tab("https://a.test/".into(), research.clone(), None);
    let opener = app.tabs[opener].id;
    let popup = app.insert_agent_tab("https://a.test/popup".into(), research.clone(), None);
    app.tabs[popup].opener = Some(opener);
    let popup = app.tabs[popup].id;
    let used = app.insert_agent_tab("https://b.test/".into(), other.clone(), None);
    let used = app.tabs[used].id;
    app.tab_menu_picked(used, TabAction::KeepTab);
    let private = app.insert_agent_tab("https://c.test/".into(), other.clone(), None);
    app.tabs[private].private = true;
    let private = app.tabs[private].id;
    app.group_menu_picked("restart-one", GroupAction::Toggle);
    // Closing and reopening Tachyon, or a crash after the last save.
    app.save_session();
    let last_run = app.first_id..app.next_id;
    drop(app);

    let mut app = start(true, false);
    let strip: Vec<_> = app
        .tabs
        .iter()
        .map(|t| (t.url.as_str(), t.agent, t.work.previous_tab))
        .collect();
    assert_eq!(
        strip,
        [
            ("", false, None),
            ("https://a.test/", true, Some(opener)),
            ("https://a.test/popup", true, Some(popup)),
            ("https://b.test/", true, Some(used)),
        ],
        "in place, and never the private tab"
    );
    assert_eq!(app.active, 0, "The user's own tab stays in front");
    assert!(app.tabs.iter().all(|t| !last_run.contains(&t.id)));
    let (a, b, c) = (app.tabs[1].id, app.tabs[2].id, app.tabs[3].id);
    assert_eq!(app.tabs[1].work.owner.as_ref(), Some(&research));
    assert_eq!(app.tabs[1].group, "restart-one");
    assert_eq!(app.tabs[2].opener, Some(a));
    assert!(app.tabs[3].work.important, "The user's use still counts");
    assert_eq!(app.tabs[3].work.owner.as_ref(), Some(&other));
    let group = &app.agent_groups["restart-one"];
    assert!(group.folded && group.label == "Research");

    // Each agent hears once which of its tabs came back as which.
    let notice = mcp::restored::take("restart-one").unwrap();
    assert_eq!(
        notice["tabs"],
        serde_json::json!([{"previous_tab":opener,"tab":a},{"previous_tab":popup,"tab":b}])
    );
    assert_eq!(
        mcp::restored::take("restart-two").unwrap()["tabs"],
        serde_json::json!([{"previous_tab":used,"tab":c}])
    );
    // An old ID never reaches a new tab, and says what happened to it.
    let stale = app.mcp_tab_index(Some(opener)).unwrap_err();
    assert!(stale.contains(&format!("is now tab {a}")), "{stale}");
    let gone = app.missing_tab(private, None);
    assert!(gone.contains("from before Tachyon restarted"), "{gone}");
    // Closing an agent tab distinguishes already-closed only for its verified owning session.
    app.close_agent_tab(1);
    let closed_own = app.missing_tab(a, Some(&research));
    assert!(
        closed_own.starts_with(&format!("Tab {a} not found"))
            && closed_own.contains("already closed"),
        "{closed_own}"
    );
    assert_eq!(
        app.missing_tab(a, Some(&other)),
        format!("Tab {a} not found")
    );
    assert_eq!(app.missing_tab(a, None), format!("Tab {a} not found"));

    // Closing a personal tab never discloses closed-tab detail to legacy or agent callers.
    let personal_idx = app.push_tab("https://personal.test/".into(), String::new());
    let personal_id = app.tabs[personal_idx].id;
    app.close_tab_for(personal_idx, ResumeCause::UserInput);
    assert_eq!(
        app.missing_tab(personal_id, None),
        format!("Tab {personal_id} not found")
    );
    assert_eq!(
        app.missing_tab(personal_id, Some(&research)),
        format!("Tab {personal_id} not found")
    );

    // Closing a whole window also records its agent tabs in closed_tabs (scoped to owner).
    let win2 = AppWindow::new().unwrap();
    app.init_window_ui(&win2);
    app.parked.push(WindowSlot::new(2, win2));
    app.enter(2);
    let win2_personal_idx = app.push_tab("https://win2.test/".into(), String::new());
    let win2_personal = app.tabs[win2_personal_idx].id;
    let win2_agent_idx =
        app.insert_agent_tab("https://win2-agent.test/".into(), research.clone(), None);
    let win2_agent = app.tabs[win2_agent_idx].id;
    app.close_window("test");
    let win2_closed = app.missing_tab(win2_agent, Some(&research));
    assert!(
        win2_closed.starts_with(&format!("Tab {win2_agent} not found"))
            && win2_closed.contains("already closed"),
        "{win2_closed}"
    );
    assert_eq!(
        app.missing_tab(win2_agent, Some(&other)),
        format!("Tab {win2_agent} not found")
    );
    assert_eq!(
        app.missing_tab(win2_agent, None),
        format!("Tab {win2_agent} not found")
    );
    assert_eq!(
        app.missing_tab(win2_personal, None),
        format!("Tab {win2_personal} not found")
    );
    drop(app);

    // Without session restore the user starts on a new tab. Only Tachyon's own Restart brings the
    // agents' tabs back, behind it.
    let fresh = start(false, false);
    assert_eq!(fresh.tabs.len(), 1);
    assert!(!fresh.tabs[0].agent);
    drop(fresh);
    let restarted = start(false, true);
    let agents: Vec<_> = restarted.tabs.iter().map(|t| t.agent).collect();
    assert_eq!(agents, [false, true, true, true]);
    assert_eq!(restarted.active, 0);
}

#[test]
#[cfg(windows)]
fn an_agent_tab_dragged_out_of_its_group_comes_back_out_of_it() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let start = || {
        App::new(
            AppWindow::new().unwrap(),
            Paths {
                root: dir.path().into(),
            },
            None,
            (
                Config {
                    restore_session: true,
                    ..Config::default()
                },
                Vec::new(),
            ),
            Horizon::default(),
            false,
        )
    };
    let who = mcp::agent::Identity::new("loose-one", "Agent", "Research");
    let mut app = start();
    app.insert_agent_tab("https://a.test/".into(), who.clone(), None);
    let b = app.insert_agent_tab("https://b.test/".into(), who.clone(), None);
    // The user drags the agent's second tab in front of their own.
    app.handle_ui(UiEvent::MoveTab(b, 0));
    let strip = |app: &App| {
        app.tabs
            .iter()
            .map(|t| (t.url.clone(), t.agent, t.loose))
            .collect::<Vec<_>>()
    };
    let before = strip(&app);
    assert_eq!(
        before,
        [
            ("https://b.test/".to_owned(), true, true),
            (String::new(), false, false),
            ("https://a.test/".to_owned(), true, false),
        ]
    );
    app.save_session();
    drop(app);

    let app = start();
    assert_eq!(strip(&app), before, "in place, and still out of its group");
    assert_eq!(app.tabs[0].lane(), Lane::Free);
    assert_eq!(app.tabs[2].lane(), Lane::Group("loose-one"));
}

#[test]
fn address_completes_only_the_selected_suffix() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "New Tab".into(),
        page: Page::NewTab,
        ..Default::default()
    }])));
    ui.set_page(Page::NewTab);
    let bookmarks = Bookmarks::load(Path::new(""), &mut Vec::new());
    let mut history = History::load(Path::new(""), &mut Vec::new());
    history.record("https://x.com/home", "Home / X", 1);
    history.record("https://www.whatsapp.com/", "WhatsApp", 2);
    let edits = Rc::new(RefCell::new(Vec::new()));
    ui.on_address_edited({
        let edits = edits.clone();
        move |text| edits.borrow_mut().push(text)
    });
    let navigated = Rc::new(RefCell::new(SharedString::new()));
    ui.on_navigate({
        let navigated = navigated.clone();
        move |text| *navigated.borrow_mut() = text
    });
    let edit = |text: SharedString| {
        key(&window, text);
        let typed = edits.borrow_mut().pop().expect("an address edit");
        let rows =
            App::address_suggestions(&ui, &typed, &[], &bookmarks, &history, "https://s/?q={}");
        ui.set_suggestions(ModelRc::new(VecModel::from(rows)));
        ui.set_suggestions_open(true);
        assert!(
            edits.borrow().is_empty(),
            "completion must not issue another edit"
        );
    };
    ui.show().unwrap();
    let size = (960., 540.);
    draw(&window, 1.0, size);
    ui.invoke_focus_address();
    edit("x".into());
    assert_eq!(ui.get_address(), "x.com");
    assert_eq!(
        ui.get_suggestions().row_data(0).unwrap().url,
        "https://s/?q=x"
    );
    draw(&window, 2.0, size).save(dump.as_deref(), "address-x");
    key(&window, Key::Return);
    assert_eq!(*navigated.borrow(), "x.com");
    edit("y".into());
    assert_eq!(ui.get_address(), "xy", "typing replaces just the suffix");

    ui.invoke_focus_address();
    edit("w".into());
    assert_eq!(ui.get_address(), "whatsapp.com");
    draw(&window, 2.0, size).save(dump.as_deref(), "address-w");
    edit("h".into());
    edit(Key::Backspace.into());
    assert_eq!(ui.get_address(), "wh");
    edit(Key::Backspace.into());
    assert_eq!(ui.get_address(), "w");
    edit("h".into());
    key(&window, Key::RightArrow);
    edit("/".into());
    assert_eq!(ui.get_address(), "whatsapp.com/");

    ui.invoke_focus_address();
    edit("x".into());
    edit(Key::Delete.into());
    assert_eq!(ui.get_address(), "x");
    key(&window, Key::Home);
    edit("w".into());
    assert_eq!(
        ui.get_address(),
        "wx",
        "editing in the middle stays literal"
    );
}

/// The find bar opens beside the omnibox, which makes room for it, and stays reachable in full
/// screen; Enter and Shift+Enter walk the matches and Esc closes it.
#[test]
fn find_bar_sits_beside_the_omnibox() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![
        TabData {
            title: "The Rust Programming Language".into(),
            page: Page::Web,
            ..Default::default()
        },
        TabData {
            title: "New Tab".into(),
            page: Page::NewTab,
            ..Default::default()
        },
    ])));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    ui.set_address("https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html".into());
    let steps = Rc::new(RefCell::new(Vec::new()));
    ui.on_find_step({
        let steps = steps.clone();
        move |forward| steps.borrow_mut().push(forward)
    });
    let edited = Rc::new(RefCell::new(Vec::new()));
    ui.on_find_edited({
        let edited = edited.clone();
        move |text| edited.borrow_mut().push(text.to_string())
    });
    let closed = Rc::new(Cell::new(false));
    ui.on_close_find({
        let closed = closed.clone();
        move || closed.set(true)
    });
    ui.show().unwrap();
    let size = (1280.0, 720.0);
    let toolbar = |shot: &Shot| {
        let (top, bottom) = (36 * shot.width, 78 * shot.width);
        shot.pixels[top..bottom].to_vec()
    };
    let before = draw(&window, 1.0, size);

    ui.set_find_open(true);
    ui.set_find_text("ownership".into());
    ui.set_find_count(12);
    ui.set_find_active(3);
    ui.invoke_focus_find();
    // The bar slides open: the first frame starts it, the next one shows it done.
    draw(&window, 1.0, size);
    screen
        .now
        .set(screen.now.get() + Duration::from_millis(400));
    let open = draw(&window, 1.0, size);
    open.save(dump.as_deref(), "find-bar");
    draw(&window, 2.0, size).save(dump.as_deref(), "find-bar-2x");
    assert!(
        toolbar(&open) != toolbar(&before),
        "the bar shows in the toolbar"
    );
    // Field-colored pills along a row just inside their top edge, above any text: before, the
    // omnibox alone; after, a shorter omnibox and the find bar right of it.
    let field = |p: Rgb8Pixel| (18..=40).contains(&p.r) && p.r == p.g && p.g == p.b;
    let pills = |shot: &Shot, y: usize| {
        let mut found = Vec::new();
        let mut start = None;
        for x in 0..=shot.width {
            match (x < shot.width && field(shot.at(x, y)), start) {
                (true, None) => start = Some(x),
                (false, Some(s)) => {
                    if x - s > 50 {
                        found.push((s, x));
                    }
                    start = None;
                }
                _ => {}
            }
        }
        found
    };
    let (was, now) = (pills(&before, 44), pills(&open, 44));
    assert_eq!(was.len(), 1, "the omnibox alone: {was:?}");
    assert_eq!(now.len(), 2, "the omnibox and the find bar: {now:?}");
    assert!(now[0].1 < was[0].1, "the omnibox makes room");
    assert!((200..=330).contains(&(now[1].1 - now[1].0)), "{now:?}");

    ui.set_find_count(0);
    ui.set_find_active(0);
    draw(&window, 1.0, size).save(dump.as_deref(), "find-bar-no-match");

    // Typing goes into the bar; its keys walk the matches and close it.
    key(&window, "s");
    assert_eq!(edited.borrow().last().map(String::as_str), Some("s"));
    ui.set_find_count(4);
    key(&window, Key::Return);
    holding(&window, Key::Shift, || key(&window, Key::Return));
    assert_eq!(*steps.borrow(), [true, false]);
    key(&window, Key::Escape);
    assert!(closed.get());

    // In full screen the toolbar hides, unless the bar is open.
    ui.set_fullscreen(true);
    let full = draw(&window, 1.0, size);
    ui.set_find_open(false);
    let hidden = draw(&window, 1.0, size);
    assert!(
        field(full.at(full.width - 250, 8)),
        "the bar stays reachable"
    );
    assert!(!field(hidden.at(hidden.width - 250, 8)));
    full.save(dump.as_deref(), "find-bar-fullscreen");
}

#[test]
fn plugins_show_in_settings_the_menu_and_a_notice() {
    let (screen, dump) = setup();

    // Settings: what plugins can do, the folder, and each plugin with its switch and last error.
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Settings".into(),
        url: "tachyon://settings".into(),
        page: Page::Settings,
        ..Default::default()
    }])));
    let toggled = Rc::new(RefCell::new(Vec::new()));
    ui.on_toggle_plugin({
        let toggled = toggled.clone();
        move |id, on| toggled.borrow_mut().push((id.to_string(), on))
    });
    let plugin = |id: &str, name: &str, enabled: bool, error: &str| PluginData {
        id: id.into(),
        name: name.into(),
        enabled,
        error: error.into(),
    };
    let rows = Rc::new(VecModel::from(vec![
        plugin("event-log", "Event log", true, ""),
        plugin(
            "tab-counter",
            "Tab counter",
            true,
            "Stopped with exit code 1",
        ),
        plugin("page-notes", "Page notes", false, ""),
    ]));
    ui.set_plugins(ModelRc::from(rows.clone()));
    ui.set_mcp_url("http://127.0.0.1:9223/mcp/token".into());
    ui.set_settings_section(4);
    ui.set_page(Page::Settings);
    ui.show().unwrap();
    let size = (1024., 640.);
    let shot = draw(&window, 1., size);
    shot.save(dump.as_deref(), "plugins-settings");
    // The switches that are on are white: the first is Event log's.
    let switches: Vec<(usize, usize)> = (120..560)
        .filter_map(|y| {
            let white: Vec<_> = (840..1000).filter(|&x| shot.at(x, y).r > 240).collect();
            (white.len() > 19).then(|| (y, white[0] + 8))
        })
        .collect();
    let (y, x) = switches.first().copied().expect("a switch that is on");
    let rows_apart = switches.iter().map(|s| s.0).filter(|&s| s > y + 30).min();
    assert!(rows_apart.is_some(), "two switches are on: {switches:?}");
    press(&window, x as f32, (y + 4) as f32);
    assert_eq!(&*toggled.borrow(), &[("event-log".to_string(), false)]);
    rows.set_vec(Vec::new());
    let empty = draw(&window, 1., size);
    empty.save(dump.as_deref(), "plugins-settings-empty");
    assert!((120..560).all(|y| (840..1000).all(|x| empty.at(x, y).r <= 240)));

    // The ⋮ menu: each plugin with commands is a line of its own above Passwords, its
    // commands beside it with their shortcuts.
    let command = menu::line(plugin_host::MENU_BASE, "Log page title", "Ctrl+Shift+Y", "");
    let lines = menu::with_plugins(
        main_menu_entries(true, true, false, true),
        vec![menu::plugin_line(
            "Event log",
            vec![Line {
                entry: command.clone(),
                sub: Vec::new(),
            }],
        )],
    );
    let entries: Vec<MenuEntry> = lines.iter().map(|l| l.entry.clone()).collect();
    let at = entries.iter().position(|e| e.label == "Event log").unwrap();
    assert!(entries[at].submenu && entries[at].icon == "plugin");
    assert!(entries[at - 1].separator && entries[at + 1].separator);
    assert_eq!(entries[at + 2].id, MainAction::Passwords.id());
    assert_eq!(lines[at].sub[0].entry.id, plugin_host::MENU_BASE);
    assert_eq!(MainAction::from_id(plugin_host::MENU_BASE), None);
    let plain = main_menu_entries(true, true, false, true);
    assert_eq!(
        menu::with_plugins(plain.clone(), Vec::new()).len(),
        plain.len()
    );
    let main = open(&screen.windows, entries);
    main.menu.set_open_row(at as i32);
    main.hover_line(at);
    let sub = open(&screen.windows, vec![command]);
    sub.hover_line(0);
    hover(&main.window, -50.0, -50.0);
    assert_eq!(main.menu.get_highlighted(), at as i32);
    main.draw(1.0).save(dump.as_deref(), "plugins-menu");
    sub.draw(1.0).save(dump.as_deref(), "plugins-submenu");
    if let Some(dir) = &dump {
        // Where the commands' menu opens beside the plugin's line, as Menu places it.
        let (x, y) = (main.size.0 - 2.0, row_top(&main.entries, at) - 6.0);
        std::fs::write(dir.join("plugins-menu.txt"), format!("sub {x} {y}\n")).unwrap();
    }

    // A plugin that stopped: a notice of its own with Copy details, over the page.
    let (ui, window) = screen.app_window();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Example".into(),
        page: Page::Web,
        favicon: site_icon(66, 133, 244),
        ..Default::default()
    }])));
    ui.set_page(Page::Web);
    let copied = Rc::new(Cell::new(0));
    ui.on_copy_notice_details({
        let copied = copied.clone();
        move |id| copied.set(id)
    });
    ui.show().unwrap();
    let (width, height) = (1100usize, 360usize);
    let size = (width as f32, height as f32);
    let before = draw(&window, 1., size);
    let mut notices = notices::Notices::default();
    let id = notices.show(
        notices::Topic::plugin("event-log"),
        "Plugin Event log stopped with exit code 1. Its commands and a reload start it again."
            .into(),
        Some("details".into()),
    );
    // Another plugin's notice stacks under it; the same plugin's newer one takes its place.
    notices.show(
        notices::Topic::plugin("tab-counter"),
        "Plugin Tab counter could not start: python was not found".into(),
        Some("details".into()),
    );
    assert_eq!(notices.iter().count(), 2);
    notices.show(
        notices::Topic::plugin("tab-counter"),
        "Plugin Tab counter could not start: python was not found".into(),
        Some("details".into()),
    );
    assert_eq!(notices.iter().count(), 2);
    assert_eq!(notices.status()[0]["topic"], "plugin");
    let first = notices.iter().next().unwrap();
    assert_eq!(first.id, id);
    ui.set_notices(ModelRc::new(VecModel::from(vec![NoticeData {
        id,
        text: first.text.as_str().into(),
        details: true,
        ..Default::default()
    }])));
    let shot = draw(&window, 1., size);
    shot.save(dump.as_deref(), "plugin-notice");
    let right = width - 3;
    let covered: Vec<usize> = (0..height)
        .filter(|&y| shot.at(right, y) != before.at(right, y))
        .collect();
    assert!(!covered.is_empty(), "the notice shows");
    let middle = (covered[0] + covered.len() / 2) as f32;
    press(&window, (width - 8 - 28 - 12 - 30) as f32, middle);
    assert_eq!(copied.get(), id, "Copy details copies the plugin's details");
}

#[test]
#[cfg(windows)]
fn plugins_hear_the_browser_and_run_from_the_menu_and_their_keys() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: dir.path().into(),
    };
    let folder = paths.plugins_dir().join("event-log");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        include_str!("../../tools/plugin-example/plugin.toml"),
    )
    .unwrap();
    std::fs::write(
        folder.join("plugin.mjs"),
        include_str!("../../tools/plugin-example/plugin.mjs"),
    )
    .unwrap();
    let mut app = App::new(
        AppWindow::new().unwrap(),
        paths,
        None,
        (Config::default(), Vec::new()),
        Horizon::default(),
        false,
    );
    // Waits for `count` lines of the plugin's log that hold all of `fields`.
    let log = |count: usize, fields: serde_json::Value| -> Vec<serde_json::Value> {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let text = std::fs::read_to_string(folder.join("plugin.log")).unwrap_or_default();
            let lines: Vec<serde_json::Value> = text
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            let found = lines
                .iter()
                .filter(|line| {
                    let line = line.get("event").unwrap_or(line);
                    fields
                        .as_object()
                        .unwrap()
                        .iter()
                        .all(|(k, v)| line.get(k) == Some(v))
                })
                .count();
            if found >= count {
                return lines;
            }
            assert!(Instant::now() < until, "{fields} not in the log:\n{text}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    app.load_plugins();
    assert!(
        !app.plugins.plugins[0].running(),
        "it waits for its first event"
    );
    assert_eq!(app.models.plugins.row_count(), 1);
    assert!(app.models.plugins.row_data(0).unwrap().enabled);

    // A new tab is told once it is settled, then its page, then its close.
    let idx = app.push_tab("https://example.test/".into(), "Example".into());
    let id = app.tabs[idx].id;
    assert_eq!(app.plugin_opened, [id]);
    app.flush_opened_tabs();
    assert!(app.plugins.plugins[0].running());
    log(
        1,
        serde_json::json!({"type":"tab_opened","tab":id,"url":"https://example.test/"}),
    );
    app.handle_engine(id, EngineEvent::NavigationCompleted(None));
    log(
        1,
        serde_json::json!({"type":"page_loaded","tab":id,"title":"Example"}),
    );
    let private = app.push_tab("https://private.test/".into(), String::new());
    app.tabs[private].private = true;
    let private_id = app.tabs[private].id;
    app.handle_engine(private_id, EngineEvent::NavigationCompleted(None));
    let seen = log(
        1,
        serde_json::json!({"type":"page_loaded","tab":private_id,"private":true}),
    );
    assert!(!serde_json::json!(seen).to_string().contains("private.test"));

    // Its command from the ⋮ menu and from its shortcut, with the tab in front.
    let lines = app.plugin_menu_lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].entry.label, "Event log");
    let command = &lines[0].sub[0].entry;
    assert_eq!(
        (command.label.as_str(), command.shortcut.as_str()),
        ("Log page title", "Ctrl+Shift+Y")
    );
    app.activate(idx);
    app.plugin_menu_picked(command.id);
    log(1, serde_json::json!({"command":"page-title","tab":id}));
    let keys = shortcuts::from_virtual_key(
        u32::from(b'Y'),
        Modifiers {
            ctrl: true,
            shift: true,
            alt: false,
        },
    )
    .expect("the plugin's shortcut is in force");
    app.run_shortcut(keys);
    log(2, serde_json::json!({"command":"page-title","tab":id}));

    app.close_tab(idx);
    log(1, serde_json::json!({"type":"tab_closed","tab":id}));

    // Switched off in Settings: it ends, leaves the menu and gives its keys back.
    app.toggle_plugin("event-log".into(), false);
    assert!(!app.plugins.plugins[0].running());
    assert!(!app.models.plugins.row_data(0).unwrap().enabled);
    assert!(app.plugin_menu_lines().is_empty());
    assert_eq!(
        shortcuts::from_virtual_key(
            u32::from(b'Y'),
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            }
        ),
        None
    );
    assert!(app.notices.iter().next().is_none(), "nothing went wrong");
}

#[test]
fn chromium_settings_list_every_feature_tachyon_turns_off() {
    let (screen, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = screen.windows.borrow().last().unwrap().clone();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Settings".into(),
        url: "tachyon://settings".into(),
        page: Page::Settings,
        ..Default::default()
    }])));
    let started = Config::default().chromium;
    let show = |rows: super::chromium::Rows| {
        ui.set_chromium_switches(ModelRc::new(VecModel::from(rows.switches)));
        ui.set_chromium_missing(ModelRc::new(VecModel::from(rows.missing)));
        ui.set_chromium_always_off(ModelRc::new(VecModel::from(rows.always_off)));
        ui.set_chromium_restart(rows.restart);
    };
    let rows = super::chromium::rows(&Config::default(), Some(&started));
    assert!(!rows.restart);
    assert_eq!(
        rows.switches.len() + rows.missing.len() + rows.always_off.len(),
        crate::config::FEATURES.len()
    );
    assert!(rows
        .switches
        .iter()
        .all(|f| !f.on && !f.pending && !f.key.is_empty()));
    assert_eq!(rows.switches[0].key, "sign_in_prompt");
    assert!(rows.switches[0].warning);
    assert!(rows.always_off.iter().any(|f| f.name == "Usage statistics"));
    show(rows);
    let changes = Rc::new(RefCell::new(Vec::new()));
    ui.on_set_chromium_feature({
        let changes = changes.clone();
        move |key, on| changes.borrow_mut().push((key.to_string(), on))
    });
    ui.set_settings_section(8);
    ui.set_page(Page::Settings);
    ui.show().unwrap();
    let size = (1100., 1900.);
    let shot = draw(&window, 1., size);
    shot.save(dump.as_deref(), "settings-chromium");
    draw(&window, 1., (1100., 720.)).save(dump.as_deref(), "settings-chromium-top");

    // With the sign-in prompt on, its switch is the first white one; clicking it turns it off.
    let mut first_on = Config::default();
    first_on.chromium.insert("sign_in_prompt".into(), true);
    show(super::chromium::rows(&first_on, None));
    let on = draw(&window, 1., (1100., 720.));
    assert!(on.pixels != shot.pixels[..on.pixels.len()]);
    let white = |p: Rgb8Pixel| p.r > 240 && p.g > 240 && p.b > 240;
    let (y, x) = (100..600)
        .find_map(|y| {
            let lit: Vec<_> = (700..1080).filter(|&x| white(on.at(x, y))).collect();
            (lit.len() > 19).then(|| (y + 6, lit[0] + 8))
        })
        .expect("the sign-in prompt's switch, on");
    press(&window, x as f32, y as f32);
    assert_eq!(&*changes.borrow(), &[("sign_in_prompt".to_string(), false)]);

    // A changed switch waits for a restart, and the section says so at its top.
    let mut changed = Config::default();
    changed.chromium.insert("print_preview".into(), true);
    let rows = super::chromium::rows(&changed, Some(&started));
    assert!(rows.restart);
    let print = rows
        .switches
        .iter()
        .find(|f| f.key == "print_preview")
        .unwrap();
    assert!(print.on && print.pending);
    assert_eq!(rows.switches.iter().filter(|f| f.pending).count(), 1);
    // Before Chromium starts, nothing waits for a restart.
    assert!(!super::chromium::rows(&changed, None).restart);
    show(rows);
    let pending = draw(&window, 1., (1100., 720.));
    pending.save(dump.as_deref(), "settings-chromium-restart");
    assert!(
        (100..200).any(|y| (700..1080).filter(|&x| white(pending.at(x, y))).count() > 50),
        "a white Restart button at the top"
    );
}

#[test]
fn a_blocked_site_says_why_and_page_info_lists_what_was_blocked() {
    let (Headless { windows, .. }, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = windows.borrow().last().unwrap().clone();
    let url = "https://sentry.io/";
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "sentry.io".into(),
        url: url.into(),
        page: Page::Web,
        ..Default::default()
    }])));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    ui.set_address(url.into());
    ui.set_page_url(url.into());
    ui.set_display_address("sentry.io".into());
    ui.set_site_kind("secure".into());
    ui.set_can_go_back(true);
    let once = Rc::new(Cell::new(0));
    let always = Rc::new(Cell::new(0));
    let info = Rc::new(Cell::new(None));
    ui.on_open_blocked_once({
        let once = once.clone();
        move || once.set(once.get() + 1)
    });
    ui.on_always_allow_blocked({
        let always = always.clone();
        move || always.set(always.get() + 1)
    });
    ui.on_page_info({
        let info = info.clone();
        move |x, y, w, h| info.set(Some([x, y, w, h]))
    });
    ui.show().unwrap();
    let size = (WIDTH, HEIGHT);
    let plain = draw(&window, 1.0, size);

    let rule = crate::adblock::Blocklist::builtin()
        .rule("sentry.io")
        .unwrap();
    ui.set_blocked_host("sentry.io".into());
    ui.set_blocked_reason(rule.reason().into());
    let blocked = draw(&window, 1.0, size);
    blocked.save(dump.as_deref(), "blocked-site");
    draw(&window, 2.0, size).save(dump.as_deref(), "blocked-site-2x");
    let shot = draw(&window, 1.0, size);
    // The toolbar is untouched; the page area shows the blocked page.
    let toolbar = 78 * shot.width;
    assert_eq!(&shot.pixels[..toolbar], &plain.pixels[..toolbar]);
    assert!(shot.pixels[toolbar..] != plain.pixels[toolbar..]);

    // Open once is the white pill; Always allow sits right of it.
    let white = |p: Rgb8Pixel| p.r > 240 && p.g > 240 && p.b > 240;
    let (y, start, end) = (toolbar / shot.width..shot.height)
        .find_map(|y| {
            let mut run = 0;
            for x in 0..shot.width {
                run = if white(shot.at(x, y)) { run + 1 } else { 0 };
                if run > 70 && !white(shot.at(x + 1, y)) {
                    return Some((y, x + 1 - run, x));
                }
            }
            None
        })
        .expect("a white Open once button");
    let middle = y as f32 + 12.0;
    press(&window, (start + end) as f32 / 2.0, middle);
    assert_eq!((once.get(), always.get()), (1, 0));
    press(&window, end as f32 + 10.0 + 40.0, middle);
    assert_eq!((once.get(), always.get()), (1, 1));

    // The page info button at the omnibox's start hands Rust its place for the menu.
    let corner = (ui.get_page_info_x(), ui.get_page_info_y());
    assert!(
        (110.0..=150.0).contains(&corner.0),
        "page info is at {corner:?}"
    );
    let glyph = (corner.0 + 14.0, corner.1 + 14.0);
    hover(&window, glyph.0, glyph.1);
    draw(&window, 1.0, size).save(dump.as_deref(), "page-info-button-hover");
    press(&window, glyph.0, glyph.1);
    let [x, y, w, h] = info.get().expect("the page info button opens its menu");
    assert!((x - (glyph.0 - 14.0)).abs() < 2.0 && (y - (glyph.1 - 14.0)).abs() < 2.0);
    assert_eq!((w, h), (28.0, 28.0));
    // While typing it is the search glyph, and no button.
    info.set(None);
    ui.set_suggestions_open(true);
    draw(&window, 1.0, size);
    press(&window, glyph.0, glyph.1);
    assert!(info.get().is_none());
    ui.set_suggestions_open(false);

    // Its menu: each blocked host with a switch, on while it is blocked.
    let tab = crate::adblock::TabBlocks::default();
    for (host, n) in [
        ("www.googletagmanager.com", 3),
        ("www.google-analytics.com", 2),
        ("connect.facebook.net", 2),
        ("static.hotjar.com", 1),
    ] {
        for _ in 0..n {
            tab.record(host);
        }
    }
    let entries = super::blocked::page_info_entries(&tab.page(), |h| h == "static.hotjar.com");
    assert_eq!(entries[0].label, "Blocked on this page");
    assert!(!entries[0].enabled);
    assert_eq!(entries[1].label, "www.googletagmanager.com");
    assert!(entries[1..5].iter().all(|e| e.toggle && e.enabled));
    assert!(entries[1..4].iter().all(|e| e.checked));
    assert!(!entries[4].checked, "an allowed host shows its switch off");
    assert!(entries[5].separator);
    assert_eq!(entries[6].id, super::blocked::PAGE_INFO_EDIT);
    let menu = open(&windows, entries);
    menu.draw(1.0).save(dump.as_deref(), "page-info-menu");
    menu.hover_line(2);
    menu.draw(1.0).save(dump.as_deref(), "page-info-menu-hover");
    menu.menu.hide().unwrap();

    let empty = super::blocked::page_info_entries(&Default::default(), |_| false);
    assert_eq!(empty[0].label, "Nothing blocked on this page");
    assert_eq!(empty.len(), 3);
    let menu = open(&windows, empty);
    menu.draw(1.0).save(dump.as_deref(), "page-info-menu-empty");
    menu.menu.hide().unwrap();

    // More hosts than the menu names say how many more.
    let many = crate::adblock::TabBlocks::default();
    for i in 0..15 {
        many.record(&format!("t{i}.doubleclick.net"));
    }
    let entries = super::blocked::page_info_entries(&many.page(), |_| false);
    assert_eq!(entries.iter().filter(|e| e.toggle).count(), 12);
    assert!(entries
        .iter()
        .any(|e| e.label == "3 more hosts" && !e.enabled));
}
