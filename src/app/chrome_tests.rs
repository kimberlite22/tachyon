//! The browser chrome and its menus drawn into software buffers: the browser window and each
//! menu window into a buffer of its own. Set `TACHYON_SHOT_DIR` to a folder to get the frames
//! as PNGs, with where each menu goes over the browser window (`menus.txt`).

use super::menu::{
    address_menu_entries, bookmark_menu_entries, main_menu_entries, place, place_beside, row_top,
    tab_menu_entries, Anchor, MainAction, TabMenu, GAP, LINE, OVERLAP, PAD, SEPARATOR,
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
type Windows = RefCell<Vec<Rc<MinimalSoftwareWindow>>>;

fn last_window(windows: &Windows) -> Rc<MinimalSoftwareWindow> {
    windows.borrow().last().unwrap().clone()
}

struct Headless {
    windows: Rc<Windows>,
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
        encoder.set_compression(png::Compression::Fast);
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

/// Presses the left button at `from` and holds it.
fn grab(window: &MinimalSoftwareWindow, from: LogicalPosition) {
    window.dispatch_event(WindowEvent::PointerMoved { position: from });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button: PointerEventButton::Left,
    });
}

/// Moves a held left button to `to` and lets go.
fn drop_at(window: &MinimalSoftwareWindow, to: LogicalPosition) {
    window.dispatch_event(WindowEvent::PointerMoved { position: to });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: to,
        button: PointerEventButton::Left,
    });
}

fn drag(window: &MinimalSoftwareWindow, from: LogicalPosition, to: LogicalPosition) {
    grab(window, from);
    drop_at(window, to);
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
    row_top(entries, i) + LINE / 2.0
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

fn open(windows: &Windows, entries: Vec<MenuEntry>) -> Open {
    let menu = MenuWindow::new().unwrap();
    let window = last_window(windows);
    // As Menu does: made with no lines, given them just before it shows, and placed by the size
    // it reports then and again whenever that size changes.
    let model = menu::bind_entries(&menu);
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
    menu::fill_entries(&menu, &model, entries.clone());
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
    /// do not see tabs or notices mid-animation.
    fn app_window(&self) -> (AppWindow, Rc<MinimalSoftwareWindow>) {
        let ui = AppWindow::new().unwrap();
        ui.set_reduced_motion(true);
        let window = last_window(&self.windows);
        (ui, window)
    }
}

/// An app that keeps its files in `root`, in the newest window.
#[cfg(windows)]
fn test_app(root: &Path, cfg: Config, live_restart: bool) -> App {
    App::new(
        AppWindow::new().unwrap(),
        Paths { root: root.into() },
        None,
        (cfg, Vec::new()),
        Vortex::default(),
        live_restart,
    )
}

#[cfg(windows)]
#[test]
fn switching_windows_keeps_tab_models_suggestions_and_prompts_local() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path(), Config::default(), false);
    let first = app.ui.clone_strong();
    let idx = app.push_tab("https://first.test/".into(), "First".into());
    app.active = idx;
    app.tabs[idx].unresponsive = true;
    app.refresh_tabs();
    app.refresh_unresponsive_prompt();
    app.on_address_edited("first query".into());
    let suggestion = first.get_suggestions().row_data(0).unwrap().url;
    assert!(!first.get_unresponsive_prompt().is_empty());

    let other = AppWindow::new().unwrap();
    app.init_window_ui(&other);
    app.parked.push(WindowSlot::new(2, other.clone_strong()));
    assert!(app.enter(2));
    assert!(app.tabs.is_empty());
    assert!(!app.address_edited);
    assert_eq!(other.get_suggestions().row_count(), 0);
    app.push_tab("https://second.test/".into(), "Second".into());
    app.refresh_tabs();
    app.refresh_unresponsive_prompt();
    app.on_address_edited("second query".into());
    assert!(other.get_unresponsive_prompt().is_empty());
    assert_ne!(other.get_suggestions().row_data(0).unwrap().url, suggestion);

    assert!(app.enter(FIRST_WINDOW));
    assert_eq!(app.active, idx);
    assert!(app.tabs[idx].unresponsive);
    assert_eq!(app.ui.get_tabs().row_data(idx).unwrap().title, "First");
    assert_eq!(
        app.ui.get_suggestions().row_data(0).unwrap().url,
        suggestion
    );
    assert_eq!(other.get_tabs().row_data(0).unwrap().title, "Second");
}

/// Shows one tab, opened at `url`.
fn show_tab(ui: &AppWindow, title: &str, url: &str, page: Page) {
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: title.into(),
        url: url.into(),
        page,
        ..Default::default()
    }])));
    ui.set_active_tab(0);
    ui.set_page(page);
    ui.set_address(url.into());
    ui.set_page_url(url.into());
    let display = url.trim_start_matches("https://").trim_end_matches('/');
    ui.set_display_address(display.into());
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
    let (screen, _) = setup();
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
    render();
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
    ui.set_incoming_tab(incoming);
    ui.set_incoming_index(at);
    render();
    assert_eq!(slot(255., 20., false), at);
    ui.set_incoming_index(-1);

    ui.global::<Theme>().set_tab_height(48.);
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
    for (x, y) in [(990., 20.), (100., 80.), (-30., 20.), (100., -30.)] {
        grab(&window, position);
        hover(&window, 300., 20.);
        assert!(torn.get().is_none());
        drop_at(&window, LogicalPosition::new(x, y));
        assert_eq!(torn.take(), Some((1, 48., 16.)));
        assert!(moved.get().is_none());
    }

    // Inside the strip the same mark shows the slot a reorder will commit.
    let start = LogicalPosition::new(100., 0.);
    let end = LogicalPosition::new(300., 0.);
    ui.set_window_maximized(true);
    render();
    drag(&window, start, end);
    assert_eq!(moved.take(), Some((1, 2)));
    ui.invoke_end_tab_drag();

    // A window's only tab should still carry the whole window after a short drag.
    ui.set_tabs(ModelRc::new(VecModel::from(vec![tabs[1].clone()])));
    ui.set_active_tab(0);
    ui.set_pinned_count(0);
    render();
    grab(&window, position);
    hover(&window, 104., 20.);
    assert!(torn.get().is_none());
    hover(&window, 109., 20.);
    assert_eq!(torn.take(), Some((0, 92., 16.)));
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
    let window = last_window(&screen.windows);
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
fn bookmark_actions_have_small_rounded_corners() {
    let (screen, dump) = setup();
    let editor = BookmarkEditor::new().unwrap();
    let window = last_window(&screen.windows);
    editor.set_name_text("Reference".into());
    editor.set_url_text("https://example.org/".into());
    editor.show().unwrap();
    let shot = draw(&window, 1., (440., 250.));
    shot.save(dump.as_deref(), "bookmark-actions");

    // Find the bottom of Save, skipping the window border. Along this row the
    // outline and the solid fill both draw a continuous horizontal edge.
    let bottom = (0..shot.height - 2)
        .rev()
        .find(|&y| shot.at(shot.width - 40, y).r > 200)
        .expect("primary action");
    let background = shot.at(shot.width - 10, bottom);
    // Measure the outer corners of Cancel and Save without assuming label widths.
    let edges = |y| {
        let mut row = (shot.width / 2..shot.width - 2).filter(|&x| shot.at(x, y) != background);
        (row.next().unwrap(), row.next_back().unwrap())
    };
    let (left, right) = edges(bottom - 15);
    let (cancel, save) = edges(bottom);
    assert!((1..=6).contains(&(cancel - left)), "Cancel corner");
    assert!((1..=6).contains(&(right - save)), "Save corner");
}

#[test]
fn settings_actions() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let requested = Rc::new(Cell::new(false));
    ui.on_make_default_browser({
        let requested = requested.clone();
        move || requested.set(true)
    });
    ui.set_page(Page::Settings);
    ui.show().unwrap();
    draw(&window, 1., (WIDTH, HEIGHT)).save(dump.as_deref(), "general-settings");
    press(&window, 1050., 173.);
    assert!(requested.get());
    ui.set_settings_section(settings_section("tachyon://settings/appearance").unwrap());
    draw(&window, 1., (WIDTH, HEIGHT)).save(dump.as_deref(), "appearance-settings");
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
        text: "Tachyon could not open a page. The browser is shutting down.".into(),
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

    copied.set(0);
    press(&window, copy_x, middle(0));
    assert_eq!(copied.get(), 1, "Copy details still works when stacked");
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

#[test]
fn many_tabs_shrink_to_icons_and_stop_before_the_new_tab_button() {
    let (screen, _) = setup();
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
    draw(&window, 1.0, (960., 540.));

    // The background tabs keep 24px slots, just their icons; the active one keeps 76px, room for
    // its icon and close button.
    let slot = |i| (ui.invoke_tab_slot_x(i), ui.invoke_tab_slot_w(i));
    assert_eq!(slot(0).1, 44.);
    assert_eq!(slot(1).1, 24.);
    // Its slot starts after the strip's 5px, the pinned tab's 44px and 19 slots of 24px.
    assert_eq!(slot(20), (505., 76.));

    // The row stops short of "+" and the caption buttons; the tabs past it do not fit.
    let row_end = 960. - 138. - 48.;
    let end = |i| slot(i).0 + slot(i).1;
    assert!(end(28) <= row_end && end(28) > row_end - 24.);
    assert!(end(29) > row_end);

    // The active tab moves by its narrow neighbours' slots.
    let moved = Rc::new(Cell::new(None));
    ui.on_move_tab({
        let moved = moved.clone();
        move |i, j| moved.set(Some((i, j)))
    });
    let drag_by = |by: f32| {
        let from = LogicalPosition::new(slot(20).0 + 23.0, 20.);
        let to = LogicalPosition::new(from.x + by, 20.);
        drag(&window, from, to);
        ui.invoke_end_tab_drag();
        moved.take()
    };
    assert_eq!(drag_by(26.), Some((20, 21)));
    assert_eq!(drag_by(-50.), Some((20, 18)));
    // Held over the caption buttons, it stops at the last slot that fits.
    assert_eq!(drag_by(300.), Some((20, 28)));
}

#[test]
fn agent_groups_fold_to_icons_behind_their_chip() {
    use agent_groups::Lane::{Free, Group, Pinned};
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    tab_drag::connect(&ui);
    let icon = site_icon(255, 0, 51);
    let label = "YouTube stats";
    // A pinned tab, two of the user's tabs, and one agent's folded group of three, laid out as
    // App::refresh_tabs lays them out.
    let lanes = [Pinned, Free, Free, Group("a"), Group("a"), Group("a")];
    ui.set_chip_probe(label.into());
    let chip = ui.get_chip_probe_width().ceil() + agent_groups::CHIP_EXTRA;
    assert!(
        chip > agent_groups::CHIP_EXTRA + 40.0,
        "the label is measured"
    );
    let (slots, totals) = agent_groups::slots(&lanes, |_| false, |_| chip);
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
            group_id: if s.grouped { 1 } else { 0 },
            ..slot_fields(s, || label.into())
        })
        .collect();
    ui.set_tabs(ModelRc::new(VecModel::from(rows)));
    ui.set_pinned_count(1);
    ui.set_active_tab(0);
    ui.set_folded_count(totals.folded as i32);
    ui.set_chips_width(totals.chips);
    ui.show().unwrap();
    draw(&window, 1.0, (960., 540.)).save(dump.as_deref(), "folded-group");

    // The chip takes the room before the group's first slot, where the user's tabs end. Folded,
    // the group's tabs take icon slots.
    let free_end = ui.invoke_tab_slot_x(3) - chip;
    let chip_x = free_end + 7.0;
    let first_icon = free_end + chip + 22.0;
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
    let browser = last_window(&windows);
    wire_callbacks(&ui, FIRST_WINDOW, &Vortex::default());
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
    let expected = 2.0 * PAD + lines * LINE + gaps * SEPARATOR;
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
        GAP as i32,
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
        GAP as i32,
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
        GAP as i32,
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
        px(OVERLAP),
        px(PAD),
    );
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
            GAP as i32,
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
            GAP as i32,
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
    let window = last_window(&screen.windows);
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
    let mut app = test_app(dir.path(), Config::default(), false);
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
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, 16, 16);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[255; 16 * 16 * 4]).unwrap();
        writer.finish().unwrap();
    }
    app.favicons
        .borrow_mut()
        .store("https://a.test/", &png_bytes)
        .unwrap();
    assert_eq!(icon(), 16);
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
    let mut app = test_app(dir.path(), Config::default(), false);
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
    let mut app = test_app(dir.path(), Config::default(), false);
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
    let mut app = test_app(dir.path(), Config::default(), false);
    let who = mcp::agent::Identity::new("test", "Agent", "");
    let open = |app: &mut App| {
        let i = app.insert_agent_tab("https://example.test/".into(), who.clone(), None);
        app.tabs[i].id
    };
    let run = |app: &mut App, call| {
        let (sender, replies) = std::sync::mpsc::channel();
        app.run_mcp_call(call, sender);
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
    let cleanup = |preview| {
        mcp::Call::Agent(mcp::agent::Command {
            who: who.clone(),
            tab: None,
            generation: None,
            include_notices: false,
            op: mcp::agent::Op::Cleanup(mcp::agent::CleanupOptions {
                preview,
                ..Default::default()
            }),
        })
    };
    let plan = run(&mut app, cleanup(true)).unwrap();
    assert_eq!(plan["would_close"], serde_json::json!([swept]));
    assert!(app.index_of(swept).is_some());
    let done = run(&mut app, cleanup(false)).unwrap();
    assert_eq!(done["closed"], serde_json::json!([swept]));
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
        test_app(
            dir.path(),
            Config {
                restore_session,
                ..Config::default()
            },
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

    // Closing a window migrates its agent tabs into the surviving window while closing user tabs.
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
    assert_eq!(app.window_of_tab(win2_agent), Some(FIRST_WINDOW));
    assert!(app
        .mcp_tab_index_for(Some(win2_agent), Some(&research))
        .is_ok());
    assert_eq!(
        app.missing_tab(win2_personal, None),
        format!("Tab {win2_personal} not found")
    );

    // Closing a Canvas-only window closes its Canvas tab and records it in closed_tabs (scoped to owner).
    let win3 = AppWindow::new().unwrap();
    app.init_window_ui(&win3);
    app.parked.push(WindowSlot::new(3, win3));
    app.enter(3);
    let canvas_idx =
        app.insert_agent_tab("https://win3-canvas.test/".into(), research.clone(), None);
    app.tabs[canvas_idx].work.canvas = true;
    let canvas_id = app.tabs[canvas_idx].id;
    app.close_window("test");
    let canvas_closed = app.missing_tab(canvas_id, Some(&research));
    assert!(
        canvas_closed.starts_with(&format!("Tab {canvas_id} not found"))
            && canvas_closed.contains("already closed"),
        "{canvas_closed}"
    );
    assert_eq!(
        app.missing_tab(canvas_id, Some(&other)),
        format!("Tab {canvas_id} not found")
    );
    assert_eq!(
        app.missing_tab(canvas_id, None),
        format!("Tab {canvas_id} not found")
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
        test_app(
            dir.path(),
            Config {
                restore_session: true,
                ..Config::default()
            },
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
fn web_huds_do_not_resize_the_page_and_zoom_buttons_work() {
    let (screen, dump) = setup();
    let (ui, browser) = screen.app_window();
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Example".into(),
        page: Page::Web,
        ..Default::default()
    }])));
    ui.set_page(Page::Web);
    ui.set_address("https://example.org/".into());
    let toggled = Rc::new(Cell::new(false));
    ui.on_toggle_zoom({
        let toggled = toggled.clone();
        move || toggled.set(true)
    });
    ui.show().unwrap();
    let size = (WIDTH, HEIGHT);
    ui.set_zoom_percent(100);
    draw(&browser, 1., size);
    let viewport = || {
        (
            ui.get_web_view_x(),
            ui.get_web_view_y(),
            ui.get_web_view_width(),
            ui.get_web_view_height(),
        )
    };
    let original = viewport();
    assert!(!ui.get_zoom_visible());
    ui.set_zoom_percent(110);
    draw(&browser, 1., size);
    assert!(ui.get_zoom_visible());
    let (x, y) = (ui.get_zoom_right(), ui.get_zoom_bottom());
    press(&browser, x - 24., y - 14.);
    assert!(toggled.get());
    ui.set_zoom_open(true);
    let shot = draw(&browser, 1., size);
    shot.save(dump.as_deref(), "hud-toolbar");
    assert_eq!(viewport(), original);
    ui.set_zoom_percent(100);
    assert!(ui.get_zoom_visible());
    ui.set_zoom_open(false);
    assert!(!ui.get_zoom_visible());
    ui.set_zoom_percent(125);
    ui.set_page(Page::Settings);
    assert!(!ui.get_zoom_visible());
    ui.hide().unwrap();

    let popup = BrowserHud::new().unwrap();
    let window = last_window(&screen.windows);
    let actions = Rc::new(RefCell::new(Vec::new()));
    popup.on_zoom({
        let actions = actions.clone();
        move |step| actions.borrow_mut().push(step)
    });
    popup.set_outline(true);
    popup.set_available_width(380.);
    popup.show().unwrap();
    for (kind, message, name) in [
        (HudKind::Zoom, "110%", "hud-zoom"),
        (
            HudKind::Link,
            "https://example.org/articles/browser/viewport/links/with/a/long/path/and/more",
            "hud-link",
        ),
        (
            HudKind::Fullscreen,
            "Press Esc to exit full screen",
            "hud-page-fullscreen",
        ),
        (
            HudKind::Fullscreen,
            "Press F11 to exit full screen",
            "hud-browser-fullscreen",
        ),
    ] {
        popup.set_kind(kind);
        popup.set_message(message.into());
        let (w, h) = (
            popup.get_natural_width().ceil(),
            popup.get_natural_height().ceil(),
        );
        assert!(w > 100. && w <= 380.);
        let shot = draw(&window, 1., (w, h));
        assert!(shot.pixels.iter().any(|pixel| pixel.r > 150));
        on_screen(&shot, &[[0., 0., w, h]], 0.).save(dump.as_deref(), name);
        if kind == HudKind::Zoom {
            for x in [23., w * 0.57, w - 36.] {
                press(&window, x, h / 2.);
            }
            assert_eq!(actions.borrow().as_slice(), &[-1, 1, 0]);
        } else if kind == HudKind::Link {
            assert_eq!(w, 380.);
        }
    }
    popup.hide().unwrap();
}

#[test]
#[cfg(windows)]
fn source_change_keeps_fullscreen_hint_and_clears_link_and_zoom() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(
        dir.path(),
        Config {
            restore_session: false,
            ..Config::default()
        },
        false,
    );
    let idx = app.push_tab("https://example.org/".into(), "Example".into());
    app.active = idx;
    let id = app.tabs[idx].id;

    // A page calling history.pushState right after entering fullscreen must not dismiss the hint.
    app.page_fullscreen = true;
    app.huds.seed_transient(HudKind::Fullscreen);
    app.huds.seed_link();
    app.handle_engine(
        id,
        EngineEvent::SourceChanged("https://example.org/spoof".into()),
    );
    assert!(app.huds.has_transient(HudKind::Fullscreen));
    assert!(app.huds.timer_running());
    assert!(!app.huds.has_link());

    // Exiting fullscreen dismisses the hint immediately.
    app.page_fullscreen = false;
    app.fullscreen_hint();
    assert!(!app.huds.has_transient(HudKind::Fullscreen));
    assert!(!app.huds.timer_running());

    // A zoom popup is still dismissed on SourceChanged.
    app.huds.seed_transient(HudKind::Zoom);
    app.ui.set_zoom_open(true);
    app.huds.seed_link();
    app.handle_engine(
        id,
        EngineEvent::SourceChanged("https://example.org/other".into()),
    );
    assert!(!app.huds.has_transient(HudKind::Zoom));
    assert!(!app.huds.timer_running());
    assert!(!app.ui.get_zoom_open());
    assert!(!app.huds.has_link());
}

#[test]
fn address_completes_only_the_selected_suffix() {
    let (screen, _) = setup();
    let ui = AppWindow::new().unwrap();
    let window = last_window(&screen.windows);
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
    key(&window, Key::Return);
    assert_eq!(*navigated.borrow(), "x.com");
    edit("y".into());
    assert_eq!(ui.get_address(), "xy", "typing replaces just the suffix");

    ui.invoke_focus_address();
    edit("w".into());
    assert_eq!(ui.get_address(), "whatsapp.com");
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
    let mut app = test_app(dir.path(), Config::default(), false);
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
fn a_blocked_site_says_why_and_page_info_lists_what_was_blocked() {
    let (screen, _) = setup();
    let ui = AppWindow::new().unwrap();
    let window = last_window(&screen.windows);
    show_tab(&ui, "sentry.io", "https://sentry.io/", Page::Web);
    ui.set_site_kind("secure".into());
    let info = Rc::new(Cell::new(None));
    ui.on_page_info({
        let info = info.clone();
        move |x, y, w, h| info.set(Some([x, y, w, h]))
    });
    ui.show().unwrap();
    draw(&window, 1.0, (WIDTH, HEIGHT));

    // The page info button at the omnibox's start hands Rust its place for the menu.
    let corner = (ui.get_page_info_x(), ui.get_page_info_y());
    assert!(
        (110.0..=150.0).contains(&corner.0),
        "page info is at {corner:?}"
    );
    let glyph = (corner.0 + 14.0, corner.1 + 14.0);
    press(&window, glyph.0, glyph.1);
    let [x, y, w, h] = info.get().expect("the page info button opens its menu");
    assert!((x - (glyph.0 - 14.0)).abs() < 2.0 && (y - (glyph.1 - 14.0)).abs() < 2.0);
    assert_eq!((w, h), (28.0, 28.0));
    // While typing it is the search glyph, and no button.
    info.set(None);
    ui.set_suggestions_open(true);
    press(&window, glyph.0, glyph.1);
    assert!(info.get().is_none());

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
    assert!(!entries[0].enabled);
    assert_eq!(entries[1].label, "www.googletagmanager.com");
    assert!(entries[1..5].iter().all(|e| e.toggle && e.enabled));
    assert!(entries[1..4].iter().all(|e| e.checked));
    assert!(!entries[4].checked, "an allowed host shows its switch off");
    assert!(entries[5].separator);
    assert_eq!(entries[6].id, super::blocked::PAGE_INFO_EDIT);

    let empty = super::blocked::page_info_entries(&Default::default(), |_| false);
    assert_eq!(empty.len(), 3);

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

#[test]
fn http_auth_uses_chrome_space_and_keeps_answers_with_the_challenge() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let url = "http://router.test:8080/";
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Router".into(),
        url: url.into(),
        page: Page::Web,
        ..Default::default()
    }])));
    ui.set_page(Page::Web);
    ui.set_address(url.into());
    ui.set_page_url(url.into());
    ui.set_display_address("router.test:8080".into());
    ui.set_site_kind("insecure".into());
    let answers = Rc::new(RefCell::new(Vec::new()));
    ui.on_answer_auth({
        let answers = answers.clone();
        move |id, submit, username, password| {
            answers
                .borrow_mut()
                .push((id, submit, username.len(), password.len()));
        }
    });
    ui.show().unwrap();
    let render = || draw(&window, 1.0, (960., 400.));
    render();
    let top = ui.get_web_view_y();
    ui.set_auth_title("Sign in to router.test:8080".into());
    ui.set_auth_realm("Administration".into());
    ui.set_auth_id(1);
    let prompt = render();
    prompt.save(dump.as_deref(), "http-auth");
    assert!(ui.get_web_view_y() > top + 30.);
    key(&window, "a");
    key(&window, Key::Tab);
    key(&window, "b");
    key(&window, "c");
    key(&window, Key::Return);
    assert_eq!(answers.borrow().as_slice(), &[(1, true, 1, 2)]);

    // Switching directly between two challenged tabs must forget unsubmitted input.
    key(&window, "x");
    ui.set_auth_title("Sign in to proxy proxy.test:3128".into());
    ui.set_auth_realm("".into());
    ui.set_auth_id(2);
    draw(&window, 1.5, (520., 360.)).save(dump.as_deref(), "http-auth-proxy");
    key(&window, Key::Escape);
    assert_eq!(answers.borrow().last(), Some(&(2, false, 0, 0)));
    ui.set_auth_id(0);
    render();
    assert_eq!(ui.get_web_view_y(), top);
}

#[test]
fn autofill_page_prompt_bar_and_popup_render_cleanly() {
    let (Headless { windows, .. }, dump) = setup();
    let ui = AppWindow::new().unwrap();
    let window = last_window(&windows);
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Passwords".into(),
        url: "tachyon://passwords".into(),
        page: Page::Passwords,
        ..Default::default()
    }])));
    ui.set_active_tab(0);
    ui.set_page(Page::Passwords);
    ui.set_autofill_tab(0);
    ui.set_password_items(ModelRc::new(VecModel::from(vec![
        PasswordData {
            id: "pw_1".into(),
            site: "github.com".into(),
            username: "alice@example.com".into(),
            password: "".into(),
            revealed: false,
            protected: false,
            favicon: Image::default(),
        },
        PasswordData {
            id: "pw_2".into(),
            site: "stripe.com".into(),
            username: "billing@example.com".into(),
            password: "".into(),
            revealed: false,
            protected: true,
            favicon: Image::default(),
        },
    ])));
    ui.set_card_items(ModelRc::new(VecModel::from(vec![CardData {
        id: "card_1".into(),
        title: "Personal Visa ending 4242".into(),
        subtitle: "Alice Example, 08/28".into(),
        number: "".into(),
        cvc: "".into(),
        revealed: false,
        protected: true,
    }])));
    ui.set_never_save_sites(ModelRc::new(VecModel::from(vec![SharedString::from(
        "bank.example",
    )])));
    ui.show().unwrap();
    let size = (WIDTH, HEIGHT);
    draw(&window, 1.0, size).save(dump.as_deref(), "autofill-passwords");

    ui.set_autofill_tab(1);
    let card = draw(&window, 1.0, size);
    let mut other = ui.get_card_items().row_data(0).unwrap();
    other.title = "Work Mastercard ending 4444".into();
    let saved = ui.get_card_items();
    ui.set_card_items(ModelRc::new(VecModel::from(vec![other])));
    let other_card = draw(&window, 1.0, size);
    assert!(card.pixels != other_card.pixels, "a card shows its name");
    ui.set_card_items(saved);
    ui.set_autofill_editing(true);
    ui.set_autofill_edit_protected(true);
    let editor = draw(&window, 1.0, size);
    editor.save(dump.as_deref(), "autofill-cards");
    assert!(card.pixels != editor.pixels, "the card editor opens");

    // Save/update bar over a web page.
    ui.set_autofill_editing(false);
    ui.set_page(Page::Web);
    ui.set_address("https://github.com/login".into());
    ui.set_page_url("https://github.com/login".into());
    ui.set_display_address("github.com".into());
    let plain_web = draw(&window, 1.0, size);
    ui.set_autofill_prompt_text("Save password for github.com?".into());
    ui.set_autofill_prompt_action("Save".into());
    ui.set_autofill_prompt_has_never(true);
    ui.set_autofill_prompt_login(true);
    ui.set_autofill_prompt_username("alice@example.com".into());
    ui.set_autofill_prompt_password("mR7-kq2Wzt9.HcVx4eJ!".into());
    let prompt_shot = draw(&window, 1.0, size);
    prompt_shot.save(dump.as_deref(), "autofill-prompt");
    assert!(plain_web.pixels != prompt_shot.pixels);
    ui.set_autofill_prompt_revealed(true);
    let revealed = draw(&window, 1.0, size);
    revealed.save(dump.as_deref(), "autofill-prompt-revealed");
    assert!(prompt_shot.pixels != revealed.pixels);
    draw(&window, 1.0, (760.0, HEIGHT)).save(dump.as_deref(), "autofill-prompt-narrow");

    // The key button, left of the star, opens the site's passwords below it.
    ui.set_autofill_prompt_text("".into());
    let at = Rc::new(Cell::new(None));
    ui.on_passwords_menu({
        let at = at.clone();
        move |x, y, w, h| at.set(Some([x, y, w, h]))
    });
    let without = draw(&window, 1.0, size);
    ui.set_show_passwords_key(true);
    let with_key = draw(&window, 1.0, size);
    with_key.save(dump.as_deref(), "autofill-key");
    let left = (0..WIDTH as usize)
        .find(|&x| (45..85).any(|y| without.at(x, y) != with_key.at(x, y)))
        .expect("the key button shows");
    let y = (45..85)
        .find(|&y| (left..left + 16).any(|x| without.at(x, y) != with_key.at(x, y)))
        .unwrap();
    press(&window, left as f32 + 8.0, y as f32 + 3.0);
    let [_, _, w, h] = at.get().expect("a click on the key asks for the menu");
    assert_eq!((w, h), (26.0, 26.0));

    let login = |id: &str, name: &str, site: &str| crate::autofill::Suggestion {
        id: id.into(),
        kind: crate::autofill::EntryKind::Password,
        title: name.into(),
        subtitle: site.into(),
    };
    let one = [login("pw_1", "alice@example.com", "github.com")];
    let two = [
        one[0].clone(),
        login("pw_2", "work@example.com", "github.com"),
    ];
    let unsaved = crate::autofill::SavePrompt::NewPassword {
        site: "https://github.com/".into(),
        username: "bob@example.com".into(),
        password: "secret".into(),
    };
    for (name, logins, unsaved) in [
        ("autofill-menu", &two[..], Some(&unsaved)),
        ("autofill-menu-one", &one[..], None),
        ("autofill-menu-none", &[][..], None),
    ] {
        let entries: Vec<_> =
            super::autofill_ui::passwords_menu_lines("github.com", logins, unsaved)
                .into_iter()
                .map(|l| l.entry)
                .collect();
        assert!(entries.iter().all(|e| !e.label.contains("secret")));
        open(&windows, entries)
            .draw(1.0)
            .save(dump.as_deref(), name);
    }

    // Non-focus-stealing dropdown popup.
    let popup = AutofillPopup::new().unwrap();
    let popup_win = last_window(&windows);
    popup.set_items(ModelRc::new(VecModel::from(vec![
        AutofillSuggestion {
            id: "generate".into(),
            title: "Suggest strong password".into(),
            subtitle: "".into(),
        },
        AutofillSuggestion {
            id: "pw_1".into(),
            title: "alice@example.com".into(),
            subtitle: "github.com".into(),
        },
        AutofillSuggestion {
            id: "pw_2".into(),
            title: "work@example.com".into(),
            subtitle: "github.com".into(),
        },
    ])));
    popup.set_highlighted(0);
    popup.set_outline(true);
    popup.show().unwrap();
    let pw = popup.get_natural_width().ceil() as u32;
    let ph = popup.get_natural_height().ceil() as u32;
    assert!(pw >= 240 && ph >= 80);
    let popup_shot = draw(&popup_win, 1.0, (pw as f32, ph as f32));
    popup_shot.save(dump.as_deref(), "autofill-popup");
    popup.set_highlighted(1);
    let second = draw(&popup_win, 1.0, (pw as f32, ph as f32));
    assert!(popup_shot.pixels != second.pixels, "the highlight moves");
    let picked = Rc::new(Cell::new(None));
    popup.on_picked({
        let picked = picked.clone();
        move |i| picked.set(Some(i))
    });
    // The last of three 44px rows, 2px apart after 4px of padding.
    press(&popup_win, pw as f32 / 2.0, 118.0);
    assert_eq!(picked.get(), Some(2));
    popup.hide().unwrap();
}

#[test]
#[cfg(windows)]
fn bypassed_certificate_indicator_follows_the_host_and_request_context() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let start = || {
        App::new(
            AppWindow::new().unwrap(),
            Paths {
                root: dir.path().into(),
            },
            None,
            (Config::default(), Vec::new()),
            Vortex::default(),
            false,
        )
    };
    let mut app = start();
    let url = "https://Router.test:8443/admin";
    let mut other = WindowSlot::new(2, AppWindow::new().unwrap());
    other.tabs.push(Tab::new(42, url.into(), String::new()));
    app.parked.push(other);
    app.tabs = vec![Tab::new(1, url.into(), String::new())];
    app.active = 0;
    let check = |app: &mut App, expected: &str| {
        app.sync_address();
        assert_eq!(app.ui.get_site_kind().as_str(), expected);
    };
    check(&mut app, "secure");
    app.remember_cert_bypass("Router.test".into());
    check(&mut app, "cert-error");
    assert_eq!(app.parked[0].ui.get_site_kind(), "cert-error");
    app.tabs[0] = Tab::new(2, "https://router.test/status".into(), String::new());
    check(&mut app, "cert-error");
    app.tabs[0].url = "https://other.router.test/".into();
    check(&mut app, "secure");
    app.tabs[0].url = "http://router.test/".into();
    check(&mut app, "insecure");
    app.tabs[0].url = url.into();
    app.tabs[0].private = true;
    check(&mut app, "secure");
    app.remember_cert_bypass("router.test".into());
    check(&mut app, "cert-error");
    app.tabs[0].drop_view();
    check(&mut app, "secure");
    app.tabs[0].private = false;
    check(&mut app, "cert-error");
    drop(app);
    let mut restarted = start();
    restarted.tabs = vec![Tab::new(1, url.into(), String::new())];
    restarted.active = 0;
    check(&mut restarted, "secure");
}

#[test]
fn cert_error_warning_renders_and_actions_fire() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let went_back = Rc::new(Cell::new(0));
    let proceeded = Rc::new(Cell::new(0));
    ui.on_cert_error_go_back({
        let went_back = went_back.clone();
        move || went_back.set(went_back.get() + 1)
    });
    ui.on_cert_error_proceed({
        let proceeded = proceeded.clone();
        move || proceeded.set(proceeded.get() + 1)
    });
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "192.168.1.1".into(),
        url: "https://192.168.1.1/".into(),
        page: Page::Web,
        ..Default::default()
    }])));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    ui.set_address("https://192.168.1.1/".into());
    ui.set_page_url("https://192.168.1.1/".into());
    ui.set_display_address("192.168.1.1".into());
    ui.set_can_go_back(true);
    ui.show().unwrap();
    let plain = draw(&window, 1.0, (WIDTH, HEIGHT));

    ui.set_site_kind("cert-error".into());
    let warning = |code| {
        // A click in the previous case leaves the pointer on a button, changing its fill.
        hover(&window, 20.0, HEIGHT / 2.0);
        let info = webview::info_from_cef(code, "https://192.168.1.1/", None);
        cert_error::show_warning(&ui, Some(&info));
        draw(&window, 1.0, (WIDTH, HEIGHT))
    };
    // Also verify cert error takes precedence if blocked_host happens to be non-empty.
    ui.set_blocked_host("192.168.1.1".into());
    ui.set_blocked_reason("on the ads list".into());
    let shot = warning(cef::Errorcode::CERT_AUTHORITY_INVALID);
    shot.save(dump.as_deref(), "cert-error-warning");
    assert!(plain.pixels != shot.pixels);
    ui.set_blocked_host("".into());
    ui.set_site_prompt("Allow page.test to use your microphone?".into());
    ui.set_autofill_prompt_text("Save password?".into());
    assert!(draw(&window, 1.0, (WIDTH, HEIGHT)).pixels == shot.pixels);

    let (go_back_x, go_back_y, right_of_back) = back_button(&shot);
    press(&window, go_back_x, go_back_y);
    assert_eq!(went_back.get(), 1);
    assert_eq!(proceeded.get(), 0);

    let danger_xs = |shot: &Shot, start: usize, y: f32| {
        (start..WIDTH as usize)
            .filter(|&x| {
                let p = shot.at(x, y as usize);
                p.r > p.g.saturating_add(40) && p.r > p.b.saturating_add(40)
            })
            .collect::<Vec<_>>()
    };
    let xs = danger_xs(&shot, right_of_back, go_back_y);
    assert!(!xs.is_empty(), "Proceed anyway danger button is visible");
    let proceed_x = (xs[0] + xs.last().unwrap()) as f32 / 2.0;
    press(&window, proceed_x, go_back_y);
    assert_eq!(went_back.get(), 1);
    assert_eq!(proceeded.get(), 1);

    for (code, name) in [
        (cef::Errorcode::CERT_REVOKED, "cert-error-revoked"),
        (
            cef::Errorcode::CERT_KNOWN_INTERCEPTION_BLOCKED,
            "cert-error-interception",
        ),
    ] {
        let blocked = warning(code);
        blocked.save(dump.as_deref(), name);
        let (x, y, right) = back_button(&blocked);
        assert!(danger_xs(&blocked, right, y).is_empty());
        press(&window, proceed_x, y);
        assert_eq!(proceeded.get(), 1);
        let before = went_back.get();
        press(&window, x, y);
        assert_eq!(went_back.get(), before + 1);
    }
    let covered = draw(&window, 1.0, (WIDTH, HEIGHT));
    cert_error::show_warning(&ui, None);
    let restored = draw(&window, 1.0, (WIDTH, HEIGHT));
    assert!(restored.pixels != covered.pixels);
    ui.set_site_prompt("".into());
    ui.set_autofill_prompt_text("".into());
    assert!(draw(&window, 1.0, (WIDTH, HEIGHT)).pixels != restored.pixels);
}

fn back_button(shot: &Shot) -> (f32, f32, usize) {
    // Find the primary white Go back button by looking for a contiguous horizontal white run.
    let mut min_x = usize::MAX;
    let mut max_x = 0;
    let mut button_ys = Vec::new();
    for y in 120..HEIGHT as usize {
        let mut run_start = None;
        for x in 0..WIDTH as usize {
            let p = shot.at(x, y);
            let white = p.r >= 245 && p.g >= 245 && p.b >= 245;
            if white {
                run_start.get_or_insert(x);
            } else if let Some(start) = run_start.take() {
                if x - start >= 40 {
                    button_ys.push(y);
                    min_x = min_x.min(start);
                    max_x = max_x.max(x - 1);
                }
            }
        }
        if let Some(start) = run_start {
            if WIDTH as usize - start >= 40 {
                button_ys.push(y);
                min_x = min_x.min(start);
                max_x = max_x.max(WIDTH as usize - 1);
            }
        }
    }
    assert!(!button_ys.is_empty(), "Go back primary button is visible");
    let go_back_x = (min_x + max_x) as f32 / 2.0;
    let go_back_y = (button_ys[0] + *button_ys.last().unwrap()) as f32 / 2.0;
    (go_back_x, go_back_y, max_x + 8)
}

#[test]
fn permission_bar_answers_the_displayed_request_and_settings_show_saved_choices() {
    use webview::permissions::{Permission, Question};
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let origin = "https://meet.example";
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Meeting".into(),
        url: origin.into(),
        page: Page::Web,
        ..Default::default()
    }])));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    ui.set_address(origin.into());
    ui.set_page_url(origin.into());
    ui.set_display_address("meet.example".into());
    let clicked = Rc::new(Cell::new(None));
    ui.on_answer_site_prompt({
        let clicked = clicked.clone();
        move |id, answer| clicked.set(Some((id, answer)))
    });
    ui.show().unwrap();
    let size = (WIDTH, HEIGHT);
    let plain = draw(&window, 1., size);
    plain.save(dump.as_deref(), "web-toolbar");
    let mut q = Question {
        id: 17,
        origin: origin.into(),
        page: origin.into(),
        kinds: vec![Permission::Camera, Permission::Microphone],
    };
    ui.set_site_prompt_id(q.id);
    ui.set_site_prompt(q.prompt().into());
    let prompt = draw(&window, 1., size);
    prompt.save(dump.as_deref(), "permission-prompt");
    let x = WIDTH as usize - 3;
    let top = (0..HEIGHT as usize)
        .find(|&y| prompt.at(x, y) != plain.at(x, y))
        .unwrap();
    for (offset, answer) in [(22., 0), (80., 1), (160., 2)] {
        press(&window, WIDTH - offset, top as f32 + 21.);
        assert_eq!(clicked.take(), Some((q.id, answer)));
    }
    q.kinds = vec![Permission::Screen, Permission::SystemAudio];
    ui.set_site_once(q.once());
    ui.set_site_prompt(q.prompt().into());
    let once = draw(&window, 1., size);
    assert!(once.pixels != prompt.pixels);
    once.save(dump.as_deref(), "permission-screen");

    let rows = [Permission::Camera, Permission::Microphone]
        .into_iter()
        .map(|kind| PermissionData {
            origin: origin.into(),
            kind: kind as i32,
            label: kind.label().into(),
            allowed: kind == Permission::Camera,
        })
        .collect::<Vec<_>>();
    let mut entries = blocked::permission_entries(&rows, None);
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.toggle)
            .map(|e| e.checked)
            .collect::<Vec<_>>(),
        [true, false]
    );
    entries.extend(blocked::look_entries(true));
    entries.extend(blocked::page_info_entries(&Default::default(), |_| false));
    let menu = open(&screen.windows, entries);
    menu.draw(1.).save(dump.as_deref(), "permission-menu");
    menu.menu.hide().unwrap();

    ui.set_site_prompt("".into());
    ui.set_tabs(ModelRc::new(VecModel::from(vec![TabData {
        title: "Settings".into(),
        url: "tachyon://settings/privacy".into(),
        page: Page::Settings,
        ..Default::default()
    }])));
    ui.set_address("tachyon://settings/privacy".into());
    ui.set_display_address("tachyon://settings/privacy".into());
    ui.set_page_url("tachyon://settings/privacy".into());
    ui.set_page(Page::Settings);
    ui.set_settings_section(settings_section("tachyon://settings/privacy").unwrap());
    let mut cfg = Config::default();
    let switches = chromium::rows(&cfg, None).switches;
    ui.set_switches(ModelRc::new(VecModel::from(switches)));
    let before = draw(&window, 1., size);
    ui.set_permissions(ModelRc::new(VecModel::from(rows)));
    let settings = draw(&window, 1., size);
    assert!(before.pixels != settings.pixels);
    settings.save(dump.as_deref(), "permission-settings");
    let started = cfg.chromium.clone();
    cfg.chromium.insert("widevine".into(), true);
    let on = chromium::rows(&cfg, None);
    ui.set_switches(ModelRc::new(VecModel::from(on.switches)));
    let enabled = draw(&window, 1., size);
    assert!(settings.pixels != enabled.pixels, "the switch turns on");
    let pending = chromium::rows(&cfg, Some(&started));
    ui.set_switches(ModelRc::new(VecModel::from(pending.switches)));
    let restart = draw(&window, 1., size);
    restart.save(dump.as_deref(), "privacy-restart");
    assert!(enabled.pixels != restart.pixels, "a restart is offered");
}

#[test]
fn external_protocol_prompt_and_settings_rows() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let size = (1100.0, 420.0);
    show_tab(&ui, "Example", "https://example.com/invite", Page::Web);

    let answers = Rc::new(RefCell::new(Vec::new()));
    ui.on_answer_protocol_prompt({
        let answers = answers.clone();
        move |id, answer| answers.borrow_mut().push((id.to_string(), answer))
    });
    let removed = Rc::new(RefCell::new(Vec::new()));
    ui.on_remove_protocol_allow({
        let removed = removed.clone();
        move |origin, scheme| {
            removed
                .borrow_mut()
                .push((origin.to_string(), scheme.to_string()))
        }
    });
    let cleared = Rc::new(Cell::new(false));
    ui.on_clear_protocol_allows({
        let cleared = cleared.clone();
        move || cleared.set(true)
    });

    ui.show().unwrap();
    let plain = draw(&window, 1.0, size);

    ui.set_protocol_prompt_text("Open discord link from example.com?".into());
    ui.set_protocol_prompt_can_allow(true);
    ui.set_protocol_prompt_id("1".into());
    let shown = draw(&window, 1.0, size);
    shown.save(dump.as_deref(), "external-protocol-prompt");
    assert!(plain.pixels != shown.pixels);

    let (w, h) = (size.0 as usize, size.1 as usize);
    let rows: Vec<usize> = (0..h)
        .filter(|&y| shown.at(w - 3, y) != plain.at(w - 3, y))
        .collect();
    assert!(
        (40..=46).contains(&rows.len()),
        "prompt height {}",
        rows.len()
    );
    let mid_y = (rows[0] + rows.len() / 2) as f32;

    // Close button, Open, and Always allow.
    press(&window, size.0 - 22.0, mid_y);
    press(&window, size.0 - 80.0, mid_y);
    press(&window, size.0 - 175.0, mid_y);
    let first = |answer| ("1".to_string(), answer);
    assert_eq!(*answers.borrow(), vec![first(0), first(1), first(2)]);

    // A prompt that takes this one's place mid-click does not get the answer.
    answers.borrow_mut().clear();
    let position = LogicalPosition::new(size.0 - 80.0, mid_y);
    grab(&window, position);
    ui.set_protocol_prompt_id("2".into());
    ui.set_protocol_prompt_text("Open steam link from example.com?".into());
    draw(&window, 1.0, size);
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    assert_eq!(*answers.borrow(), vec![first(1)]);

    // Without an origin, Always allow is hidden and Open still sits beside close.
    answers.borrow_mut().clear();
    ui.set_protocol_prompt_text("Open discord link?".into());
    ui.set_protocol_prompt_can_allow(false);
    let no_allow = draw(&window, 1.0, size);
    no_allow.save(dump.as_deref(), "external-protocol-prompt-no-allow");
    assert!(no_allow.pixels != shown.pixels);
    press(&window, size.0 - 175.0, mid_y);
    press(&window, size.0 - 80.0, mid_y);
    press(&window, size.0 - 22.0, mid_y);
    let second = |answer| ("2".to_string(), answer);
    assert_eq!(*answers.borrow(), vec![second(1), second(0)]);

    // Internal pages hide the web prompt bar.
    ui.set_protocol_prompt_text("Open discord link from example.com?".into());
    ui.set_protocol_prompt_can_allow(true);
    let settings = "tachyon://settings/privacy";
    show_tab(&ui, "Settings", settings, Page::Settings);
    ui.set_settings_section(settings_section(settings).unwrap());
    let rows = chromium::rows(&Config::default(), None);
    ui.set_switches(ModelRc::new(VecModel::from(rows.switches)));
    ui.set_permissions(ModelRc::new(VecModel::from(vec![PermissionData {
        origin: "https://meet.example.org".into(),
        kind: webview::permissions::Permission::Microphone as i32,
        label: webview::permissions::Permission::Microphone.label().into(),
        allowed: true,
    }])));
    let screen_size = (WIDTH, HEIGHT);
    // Lay the page out, then rest the pointer clear of it, so only the prompt differs.
    draw(&window, 1.0, screen_size);
    hover(&window, 5.0, HEIGHT - 5.0);
    let with_prompt = draw(&window, 1.0, screen_size);
    ui.set_protocol_prompt_text("".into());
    let settings_empty = draw(&window, 1.0, screen_size);
    assert!(
        with_prompt.pixels == settings_empty.pixels,
        "the prompt bar stays off internal pages"
    );
    ui.set_protocol_sites(ModelRc::new(VecModel::from(vec![
        ProtocolSiteData {
            origin: "https://example.com".into(),
            site: "example.com".into(),
            scheme: "discord".into(),
        },
        ProtocolSiteData {
            origin: "https://store.example".into(),
            site: "store.example".into(),
            scheme: "steam".into(),
        },
    ])));
    let settings_rows = draw(&window, 1.0, screen_size);
    settings_rows.save(dump.as_deref(), "external-protocol-settings");
    assert!(settings_empty.pixels != settings_rows.pixels);

    // Clear all, with a Remove under it for each site. Locate the newly rendered right-column
    // buttons from the diff so adding sections above External apps does not shift click targets.
    let mut bands: Vec<(usize, usize, usize, usize)> = Vec::new();
    for y in 0..HEIGHT as usize {
        let mut xs = (900..1180).filter(|&x| settings_rows.at(x, y) != settings_empty.at(x, y));
        let Some(first_x) = xs.next() else {
            continue;
        };
        let last_x = xs.next_back().unwrap_or(first_x);
        if let Some(last) = bands.last_mut().filter(|b| y <= b.1 + 4) {
            last.1 = y;
            last.2 = last.2.min(first_x);
            last.3 = last.3.max(last_x);
        } else {
            bands.push((y, y, first_x, last_x));
        }
    }
    assert_eq!(bands.len(), 3, "expected Clear all plus two Remove buttons");
    let center = |(y0, y1, x0, x1)| ((x0 + x1) as f32 / 2.0, (y0 + y1) as f32 / 2.0);
    let (clear_x, clear_y) = center(bands[0]);
    let (first_x, first_y) = center(bands[1]);
    let (second_x, second_y) = center(bands[2]);
    press(&window, second_x, second_y);
    press(&window, first_x, first_y);
    let site = |origin: &str, scheme: &str| (origin.to_string(), scheme.to_string());
    assert_eq!(
        *removed.borrow(),
        [
            site("https://store.example", "steam"),
            site("https://example.com", "discord")
        ]
    );
    assert!(!cleared.get());
    press(&window, clear_x, clear_y);
    assert!(cleared.get());
    assert_eq!(removed.borrow().len(), 2);
}

#[test]
fn downloads_popup_actions_follow_the_file() {
    let (screen, dump) = setup();
    let popup = DownloadsPopup::new().unwrap();
    let window = last_window(&screen.windows);
    theme_globals(&ThemeConfig::default(), &popup.global::<Theme>());
    let make = |id, name: &str, state, received, paused| {
        downloads::row(&webview::DownloadUpdate {
            id,
            state,
            path: std::env::temp_dir()
                .join(name)
                .to_string_lossy()
                .into_owned(),
            tab: 1,
            received,
            total: 8192,
            callback: None,
            paused,
            mime_type: String::new(),
            url: String::new(),
            error: None,
            explicit_owner: None,
            request_id: None,
        })
    };
    let items = Rc::new(VecModel::from(vec![
        make(
            1,
            "Project archive.zip",
            DownloadState::InProgress,
            4096,
            false,
        ),
        make(
            5,
            "Reference images.zip",
            DownloadState::InProgress,
            4096,
            true,
        ),
        make(
            2,
            "Meeting notes.pdf",
            DownloadState::Completed,
            8192,
            false,
        ),
        make(3, "Photo.jpg", DownloadState::Canceled, 2048, false),
        make(4, "Budget.xlsx", DownloadState::Interrupted, 1024, false),
    ]));
    popup.set_items(ModelRc::from(items.clone()));
    popup.set_outline(true);
    let events = Rc::new(RefCell::new(Vec::new()));
    let record = |kind| {
        let events = events.clone();
        move |id: SharedString| events.borrow_mut().push((kind, id.to_string()))
    };
    popup.on_pause(record("pause"));
    popup.on_resume(record("resume"));
    popup.on_cancel(record("cancel"));
    popup.on_open_file(record("open"));
    popup.on_show_in_folder(record("reveal"));
    let close = record("close");
    popup.on_dismiss(move || close("".into()));
    popup.show().unwrap();
    let (w, h) = (popup.get_natural_width(), popup.get_natural_height());
    let shot = draw(&window, 1., (w, h));
    shot.save(dump.as_deref(), "downloads-popup");
    items.set_row_data(
        0,
        make(
            1,
            "Project archive.zip",
            DownloadState::InProgress,
            6144,
            false,
        ),
    );
    let progress = draw(&window, 1., (w, h));
    // The fill starts at the left edge and advances from half to three quarters.
    assert!((88..102).any(|y| {
        let start = shot.at(20, y);
        let end = shot.at(244, y);
        start != end
            && shot.at(160, y) == end
            && progress.at(160, y) == start
            && progress.at(20, y) == start
            && progress.at(244, y) == end
    }));
    press(&window, w - 60., 74.);
    press(&window, w - 60., 134.);
    press(&window, w - 28., 134.);
    press(&window, w - 28., 74.);
    press(&window, 80., 194.);
    press(&window, w - 28., 194.);
    press(&window, 80., 254.);
    press(&window, 80., 314.);
    key(&window, Key::Escape);
    assert_eq!(
        *events.borrow(),
        vec![
            ("pause", "1".into()),
            ("resume", "5".into()),
            ("cancel", "5".into()),
            ("cancel", "1".into()),
            ("open", "2".into()),
            ("reveal", "2".into()),
            ("close", "".into()),
        ]
    );
    popup.hide().unwrap();
}

#[cfg(windows)]
#[test]
fn downloads_keep_their_audience_and_save_preference() {
    let (screen, dump) = setup();
    let dir = tempfile::tempdir().unwrap();
    let (ui, window) = screen.app_window();
    let mut app = App::new(
        ui,
        Paths {
            root: dir.path().into(),
        },
        None,
        (Config::default(), Vec::new()),
        Vortex::default(),
        false,
    );
    let mut settings = app.ui.get_settings();
    assert!(settings.ask_where_to_save);
    settings.ask_where_to_save = false;
    app.save_settings(settings);
    assert!(!Config::load(&app.paths.config()).0.ask_where_to_save);
    let owner = mcp::agent::Identity::new("test", "Agent", "");
    let idx = app.insert_agent_tab("https://example.test/".into(), owner, None);
    let tab = app.tabs[idx].id;
    let update = |id, state| webview::DownloadUpdate {
        id,
        tab,
        state,
        path: "report.txt".into(),
        received: 10,
        total: 20,
        callback: None,
        paused: false,
        mime_type: String::new(),
        url: String::new(),
        error: None,
        explicit_owner: None,
        request_id: None,
    };
    let before = screen.windows.borrow().len();
    app.on_download(update(1, DownloadState::InProgress));
    app.tabs[idx].work.important = true;
    app.on_download(update(1, DownloadState::Completed));
    assert_eq!(app.download_history.len(), 1);
    assert!(!app.ui.get_downloads_visible());
    app.ui.show().unwrap();
    let empty = draw(&window, 1., (WIDTH, HEIGHT));
    app.on_download(update(2, DownloadState::InProgress));
    assert!(app.ui.get_downloading());
    assert!(app.ui.get_downloads_visible());
    app.on_download(update(2, DownloadState::Completed));
    assert!(!app.ui.get_downloading());
    assert!(app.ui.get_download_done());
    assert_eq!(app.download_history.len(), 1);
    assert_eq!(screen.windows.borrow().len(), before);
    let shot = draw(&window, 1., (WIDTH, HEIGHT));
    shot.save(dump.as_deref(), "downloads-toolbar");
    let clicked = Rc::new(Cell::new(false));
    app.ui.on_downloads_clicked({
        let clicked = clicked.clone();
        move || clicked.set(true)
    });
    // Before the first download the address field extends into the button's slot.
    let half = app.ui.get_download_size() / 2.;
    let x = app.ui.get_download_x() as usize;
    let y = (app.ui.get_download_y() + half) as usize;
    assert_ne!(empty.at(x, y), shot.at(x, y));
    press(
        &window,
        app.ui.get_download_x() + half,
        app.ui.get_download_y() + half,
    );
    assert!(clicked.get());
    app.show_page(Page::Settings);
    draw(&window, 1., (WIDTH, HEIGHT)).save(dump.as_deref(), "downloads-settings");
    app.run_shortcut(Shortcut::NewPrivateTab);
    assert!(!app.ui.get_downloads_visible());
    let private = app.tabs[app.active].id;
    let transfer = |state| webview::DownloadUpdate {
        tab: private,
        ..update(3, state)
    };
    app.on_download(transfer(DownloadState::InProgress));
    assert!(app.ui.get_downloading());
    app.run_shortcut(Shortcut::CloseTab);
    assert!(!app.ui.get_downloading());
    assert!(app.ui.get_downloads_visible());
    app.on_download(transfer(DownloadState::Completed));
    app.run_shortcut(Shortcut::NewPrivateTab);
    assert!(!app.ui.get_downloads_visible());
    assert_eq!(app.download_history.len(), 1);
    app.ui.hide().unwrap();
}

#[test]
fn save_bar_username_is_redacted_even_with_trace_details() {
    let input = "typed-login@example.test";
    let event = UiEvent::AutofillPromptUsername(input.into());
    for details in [false, true] {
        let text = App::ui_event_text(&event, details);
        assert!(!text.is_empty());
        assert!(!text.contains(input));
    }
}

#[test]
#[cfg(windows)]
fn a_captured_login_waits_for_its_answer_on_its_own_site() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path(), Config::default(), false);
    let tab = app.tabs[app.active].id;
    let went = |app: &mut App, url: &str| {
        app.handle_engine(tab, EngineEvent::SourceChanged(url.into()));
    };
    let heard = |app: &mut App, tab: TabId, message: serde_json::Value| {
        app.handle_engine(
            tab,
            EngineEvent::AutofillEvent {
                frame_id: String::new(),
                payload: message.to_string(),
            },
        );
    };
    let capture = |username: &str, password: &str| {
        serde_json::json!({"type":"capture_password", "origin":"https://login.shop.test",
            "username":username, "password":password})
    };
    went(&mut app, "https://login.shop.test/");
    app.ui.set_page(Page::Web);
    app.refresh_toolbar();
    assert!(!app.ui.get_show_passwords_key());
    heard(&mut app, tab, serde_json::json!({"type":"login_fields"}));
    assert!(app.ui.get_show_passwords_key(), "a login page has the key");

    // The offer stays through the site's own redirects, with what the user typed into it.
    heard(&mut app, tab, capture("", "first"));
    assert_eq!(app.ui.get_autofill_prompt_password(), "first");
    app.ui.set_autofill_prompt_username("ann".into());
    app.edit_autofill_prompt_username("ann");
    went(&mut app, "https://www.shop.test/home");
    assert_ne!(app.ui.get_autofill_prompt_text(), "");
    assert_eq!(app.ui.get_autofill_prompt_username(), "ann");
    went(&mut app, "https://sso.other.test/callback");
    assert_ne!(app.ui.get_autofill_prompt_text(), "");
    assert_eq!(app.ui.get_autofill_prompt_username(), "ann");

    // Closed without an answer it stays behind the key through redirects, including cross-site
    // SSO, until a navigation the user starts leaves the site.
    app.answer_autofill_prompt(0);
    assert_eq!(app.ui.get_autofill_prompt_text(), "");
    assert_eq!(app.ui.get_autofill_prompt_password(), "");
    assert!(app.ui.get_show_passwords_key());
    went(&mut app, "https://app.other.test/callback");
    assert!(app.ui.get_show_passwords_key());
    app.handle_engine(tab, EngineEvent::UserNavigation);
    went(&mut app, "https://news.test/");
    assert!(!app.ui.get_show_passwords_key());
    went(&mut app, "https://login.shop.test/");
    assert!(!app.ui.get_show_passwords_key());

    // Saved under the corrected name, and the next password of that login is an update.
    heard(&mut app, tab, capture("wrong", "second"));
    app.edit_autofill_prompt_username("ann");
    app.answer_autofill_prompt(1);
    let store = app.autofill.store.as_ref().unwrap();
    assert_eq!(store.passwords().len(), 1);
    assert_eq!(store.passwords()[0].username, "ann");
    assert!(app.ui.get_show_passwords_key(), "a saved login has the key");
    heard(&mut app, tab, capture("ann", "typo"));
    assert_eq!(app.ui.get_autofill_prompt_action(), "Update");
    heard(&mut app, tab, capture("ann", "second"));
    assert_eq!(
        app.ui.get_autofill_prompt_text(),
        "",
        "the saved password worked, so the typo is not offered"
    );

    // An agent's tab never asks the user, whatever its page reports.
    app.current.tabs[app.current.active].agent = true;
    heard(&mut app, tab, capture("bob", "agent"));
    app.refresh_toolbar();
    assert!(app.tabs[app.active].autofill.shown().is_none());
    assert_eq!(app.ui.get_autofill_prompt_text(), "");
    assert!(!app.ui.get_show_passwords_key());
}

#[test]
fn unresponsive_label_prefers_host_then_title_then_fallback() {
    assert_eq!(
        super::unresponsive_label("https://Example.COM/path", "Heavy page"),
        "Page unresponsive: example.com is not responding."
    );
    assert_eq!(
        super::unresponsive_label("data:text/html,loop", "  Busy tab  "),
        "Page unresponsive: Busy tab is not responding."
    );
    assert_eq!(
        super::unresponsive_label("about:blank", "   "),
        "Page unresponsive: This page is not responding."
    );
}

#[test]
fn unresponsive_prompt_bar_renders_and_answers_wait_or_exit() {
    let (screen, dump) = setup();
    let (ui, window) = screen.app_window();
    let icon = site_icon(66, 133, 244);
    ui.set_tabs(ModelRc::new(VecModel::from(vec![
        TabData {
            title: "Example".into(),
            url: "https://example.com".into(),
            page: Page::Web,
            favicon: icon.clone(),
            ..Default::default()
        },
        TabData {
            title: "Other".into(),
            url: "https://other.example".into(),
            page: Page::Web,
            favicon: icon,
            ..Default::default()
        },
    ])));
    ui.set_active_tab(0);
    ui.set_page(Page::Web);
    ui.set_address("https://example.com".into());
    ui.set_page_url("https://example.com".into());
    ui.set_display_address("example.com".into());

    let answers = Rc::new(RefCell::new(Vec::<bool>::new()));
    ui.on_answer_unresponsive({
        let answers = answers.clone();
        move |terminate| answers.borrow_mut().push(terminate)
    });

    ui.show().unwrap();
    let (width, height) = (1100usize, 360usize);
    let size = (width as f32, height as f32);
    let plain = draw(&window, 1., size);

    ui.set_unresponsive_prompt("Page unresponsive: example.com is not responding.".into());
    let bar = draw(&window, 1., size);
    bar.save(dump.as_deref(), "unresponsive-prompt");

    // Measure the warning bar rows from the toolbar down along the right edge.
    let right = width - 3;
    let rows: Vec<usize> = (0..height)
        .filter(|&y| bar.at(right, y) != plain.at(right, y))
        .collect();
    assert!(
        (40..=46).contains(&rows.len()),
        "unresponsive bar is {} px tall",
        rows.len()
    );
    let mid_y = (rows[0] + rows.len() / 2) as f32;

    // Exit page is the right-most primary button (12px right padding); Wait sits to its left.
    let exit_x = (width - 12 - 40) as f32;
    let wait_x = (width - 12 - 86 - 12 - 30) as f32;
    press(&window, wait_x, mid_y);
    press(&window, exit_x, mid_y);
    assert_eq!(*answers.borrow(), vec![false, true]);

    // Clearing the prompt (tab switch or page recovery) hides the bar back to plain chrome.
    ui.set_unresponsive_prompt(SharedString::new());
    let recovered = draw(&window, 1., size);
    assert!(recovered.pixels == plain.pixels);

    // Stacking with a notice renders a divider and keeps both rows visible.
    ui.set_unresponsive_prompt("Page unresponsive: example.com is not responding.".into());
    ui.set_notices(ModelRc::new(VecModel::from(vec![NoticeData {
        id: 1,
        text: "Another notice below.".into(),
        ..Default::default()
    }])));
    let stacked = draw(&window, 1., size);
    stacked.save(dump.as_deref(), "unresponsive-prompt-stacked");
    let stacked_rows: Vec<usize> = (0..height)
        .filter(|&y| stacked.at(right, y) != plain.at(right, y))
        .collect();
    // A plain notice row without pill buttons is 40 px tall (28 px close button + padding),
    // plus the 1 px divider below the 42 px unresponsive bar.
    assert!(
        stacked_rows.len() >= rows.len() + 40,
        "stacked rows: {} px for {} px single bar",
        stacked_rows.len(),
        rows.len()
    );

    // Stacking with a site permission prompt renders a divider and keeps both rows visible.
    ui.set_notices(ModelRc::new(VecModel::default()));
    ui.set_site_prompt("Allow meet.example.org to use your microphone?".into());
    let stacked_perm = draw(&window, 1., size);
    let stacked_perm_rows: Vec<usize> = (0..height)
        .filter(|&y| stacked_perm.at(right, y) != plain.at(right, y))
        .collect();
    assert!(
        stacked_perm_rows.len() >= rows.len() + 40,
        "stacked permission rows: {} px for {} px single bar",
        stacked_perm_rows.len(),
        rows.len()
    );
    let divider_y = rows[rows.len() - 1] + 1;
    assert_ne!(
        stacked_perm.at(right, divider_y),
        stacked_perm.at(right, divider_y - 1),
        "expected divider between unresponsive and site permission prompts"
    );
    ui.set_site_prompt(SharedString::new());

    // Internal pages hide the web-tab warning bar.
    ui.set_page(Page::Settings);
    let settings_with_prompt = draw(&window, 1., size);
    ui.set_unresponsive_prompt(SharedString::new());
    let settings_plain = draw(&window, 1., size);
    assert!(settings_with_prompt.pixels == settings_plain.pixels);

    // Narrow layout check.
    ui.set_page(Page::Web);
    ui.set_unresponsive_prompt("Page unresponsive: example.com is not responding.".into());
    draw(&window, 1., (720., 360.)).save(dump.as_deref(), "unresponsive-prompt-narrow");
}

#[cfg(windows)]
#[test]
fn permission_edits_survive_restart_and_private_edits_never_reach_config() {
    use crate::notifications::Decision;
    use webview::permissions::Permission;
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let origin = "https://meet.example";
    let paths = Paths {
        root: dir.path().into(),
    };
    std::fs::write(
        paths.config(),
        format!(r#"microphone_origins = ["{origin}"]"#),
    )
    .unwrap();
    let cfg = Config::load(&paths.config());
    let mut app = App::new(
        AppWindow::new().unwrap(),
        paths,
        None,
        cfg,
        Vortex::default(),
        false,
    );
    let rows = app.permission_rows(origin, false);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].allowed);
    assert!(app.permission_rows(origin, true).is_empty());
    app.edit_permission(rows[0].clone(), false, 2);
    let path = app.paths.config();
    let (config, errors) = Config::load(&path);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(config.microphone_origins.is_empty());
    assert_eq!(
        config.site_permissions[origin][&Permission::Microphone],
        Decision::Block
    );
    let saved = std::fs::read(&path).unwrap();
    app.private_permissions
        .entry(origin.into())
        .or_default()
        .insert(Permission::Camera, Decision::Block);
    app.edit_permission(app.permission_rows(origin, true)[0].clone(), true, 1);
    assert!(app.permission_rows(origin, true)[0].allowed);
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(app.models.permissions.row_count(), 1);
    // A directory at the temporary file path forces an atomic-write failure.
    let temp = path.with_extension("tmp");
    std::fs::create_dir(&temp).unwrap();
    app.edit_permission(rows[0].clone(), false, 1);
    assert!(app.notices.has(notices::Topic::Unsaved));
    assert!(app.permission_rows(origin, false)[0].allowed);
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    std::fs::remove_dir(temp).unwrap();
    app.edit_permission(rows[0].clone(), false, 0);
    assert!(!app.notices.has(notices::Topic::Unsaved));
    assert!(Config::load(&path).0.site_permissions.is_empty());
    assert!(app.permission_rows(origin, false).is_empty());
    assert_eq!(app.permission_rows(origin, true).len(), 1);
}

#[cfg(windows)]
#[test]
fn closing_a_window_migrates_agent_tabs_silently() {
    let _screen = setup();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path(), Config::default(), false);
    let alpha = mcp::agent::Identity::new("migrate-alpha", "Agent", "Alpha");
    let beta = mcp::agent::Identity::new("migrate-beta", "Agent", "Beta");

    // Window 1 has a user tab and an existing Alpha group tab; user stays on their own tab.
    app.tabs[0].url = "https://main.test/".into();
    let main_user_id = app.tabs[0].id;
    let alpha_existing_idx =
        app.insert_agent_tab("https://alpha-1.test/".into(), alpha.clone(), None);
    let alpha_existing_id = app.tabs[alpha_existing_idx].id;
    app.active = 0;

    // Window 2 is a temporary window with a user tab, two Alpha tabs (one active, one loose),
    // a pinned Beta tab, and a Beta grouped tab.
    let add_window = |app: &mut App, id: WinId| {
        let ui = AppWindow::new().unwrap();
        app.init_window_ui(&ui);
        app.parked.push(WindowSlot::new(id, ui));
    };
    add_window(&mut app, 2);
    app.enter(2);
    app.focused = 2;
    let temp_user_idx = app.push_tab("https://temp.test/".into(), "Temp".into());
    let temp_user_id = app.tabs[temp_user_idx].id;
    let alpha_2_idx = app.insert_agent_tab("https://alpha-2.test/".into(), alpha.clone(), None);
    let alpha_2_id = app.tabs[alpha_2_idx].id;
    app.tabs[alpha_2_idx].last_active_ms = u64::MAX;
    let alpha_loose_idx =
        app.insert_agent_tab("https://alpha-loose.test/".into(), alpha.clone(), None);
    let alpha_loose_id = app.tabs[alpha_loose_idx].id;
    app.tabs[alpha_loose_idx].loose = true;
    app.tabs[alpha_loose_idx].last_active_ms = 42;
    let beta_pin_idx = app.insert_agent_tab("https://beta-pin.test/".into(), beta.clone(), None);
    let beta_pin_id = app.tabs[beta_pin_idx].id;
    app.tabs[beta_pin_idx].pinned = true;
    let beta_2_idx = app.insert_agent_tab("https://beta-2.test/".into(), beta.clone(), None);
    let beta_2_id = app.tabs[beta_2_idx].id;
    // Make alpha_2 the active tab in the closing window so its idle clock resets on migration.
    app.active = app.index_of(alpha_2_id).unwrap();

    app.close_window("the window's close button");

    assert_eq!(app.win, FIRST_WINDOW);
    assert!(app.parked.is_empty());
    // Surviving window kept the user's active tab untouched.
    assert_eq!(app.tabs[app.active].id, main_user_id);
    // Only the user tab closed (and was remembered for Ctrl+Shift+T); agent tabs migrated live.
    assert!(app.window_of_tab(temp_user_id).is_none());
    assert_eq!(app.closed.len(), 1);
    assert_eq!(app.closed[0].0.url, "https://temp.test/");
    assert!(app.closed_tabs.is_empty());
    // Order: pinned agent tab first, user tab, Alpha group reunited, loose Alpha tab, Beta group.
    let ids: Vec<_> = app.tabs.iter().map(|t| t.id).collect();
    assert_eq!(
        ids,
        vec![
            beta_pin_id,
            main_user_id,
            alpha_existing_id,
            alpha_2_id,
            alpha_loose_id,
            beta_2_id,
        ]
    );
    assert!(app.tabs[app.index_of(beta_pin_id).unwrap()].pinned);
    assert!(app.tabs[app.index_of(alpha_loose_id).unwrap()].loose);
    assert!(!app.tabs[app.index_of(alpha_2_id).unwrap()].loose);
    assert_ne!(
        app.tabs[app.index_of(alpha_2_id).unwrap()].last_active_ms,
        u64::MAX
    );
    assert_eq!(
        app.tabs[app.index_of(alpha_loose_id).unwrap()].last_active_ms,
        42
    );
    assert_eq!(app.tabs_model.row_count(), app.tabs.len());
    // Agents still resolve every migrated tab with the same ID.
    assert!(app
        .mcp_tab_index_for(Some(alpha_2_id), Some(&alpha))
        .is_ok());
    assert!(app.mcp_tab_index_for(Some(beta_2_id), Some(&beta)).is_ok());

    // Closing a window containing only non-Canvas agent tabs migrates them all.
    add_window(&mut app, 3);
    app.enter(3);
    app.focused = 3;
    let solo_idx = app.insert_agent_tab("https://solo-agent.test/".into(), beta.clone(), None);
    let solo_id = app.tabs[solo_idx].id;
    app.close_window("Ctrl+Shift+W");
    assert_eq!(app.win, FIRST_WINDOW);
    assert_eq!(app.window_of_tab(solo_id), Some(FIRST_WINDOW));
    assert_eq!(app.tabs[app.active].id, main_user_id);

    // With three windows, a grouped tab reunites with its group's window and other agent tabs
    // avoid landing in a Canvas-only window when a regular window is available.
    add_window(&mut app, 4);
    app.enter(4);
    let canvas_idx = app.insert_agent_tab("https://canvas.test/".into(), alpha.clone(), None);
    app.tabs[canvas_idx].work.canvas = true;

    let gamma = mcp::agent::Identity::new("migrate-gamma", "Agent", "Gamma");
    add_window(&mut app, 5);
    app.enter(5);
    let _gamma_win5_user = app.push_tab("https://win5.test/".into(), String::new());
    let gamma_1_idx = app.insert_agent_tab("https://gamma-1.test/".into(), gamma.clone(), None);
    let _gamma_1_id = app.tabs[gamma_1_idx].id;

    add_window(&mut app, 6);
    app.enter(6);
    app.focused = 6;
    let gamma_2_idx = app.insert_agent_tab("https://gamma-2.test/".into(), gamma.clone(), None);
    let gamma_2_id = app.tabs[gamma_2_idx].id;
    let delta = mcp::agent::Identity::new("migrate-delta", "Agent", "Delta");
    let delta_idx = app.insert_agent_tab("https://delta-1.test/".into(), delta.clone(), None);
    let delta_id = app.tabs[delta_idx].id;
    // Put the Canvas-only window first in `parked` so fallback order alone would hit it.
    app.parked.sort_by_key(|s| s.win != 4);
    app.close_window("test");
    assert_eq!(app.window_of_tab(gamma_2_id), Some(5));
    assert_ne!(app.window_of_tab(delta_id), Some(4));
    assert!(app.window_of_tab(delta_id).is_some());
}
