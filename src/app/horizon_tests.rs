//! The UI drawn with no screen behind it: Slint's software renderer paints into a plain buffer,
//! on a clock the test moves by hand. Set `TACHYON_FRAME_DIR` to a folder to get the frames of
//! the new tab page's opening as PNGs, with a log of what each one repainted.

use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize, Rgb8Pixel};

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
/// One frame at 60 Hz.
const FRAME: Duration = Duration::from_millis(16);
/// Rows above this belong to the tab strip and toolbar.
const PAGE_TOP: usize = 100;

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
    ui: AppWindow,
    pixels: Vec<Rgb8Pixel>,
    /// One line per frame: the time, and what was repainted (its bounding box, how long it took).
    log: Vec<String>,
    dump: Option<PathBuf>,
}

impl Screen {
    fn new(home_animation: bool) -> Self {
        // Like the app's own window, it reuses one buffer and repaints only what changed.
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let now = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            now: now.clone(),
        }))
        .expect("one platform per test thread");
        let ui = AppWindow::new().unwrap();
        wire_callbacks(&ui, FIRST_WINDOW);
        ui.set_settings(SettingsData {
            minimal_new_tab: true,
            home_animation,
            dark_mode: true,
            ..Default::default()
        });
        ui.show().expect("the window is shown");
        window.set_size(PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
        let dump = std::env::var_os("TACHYON_FRAME_DIR").map(PathBuf::from);
        if let Some(dir) = &dump {
            std::fs::create_dir_all(dir).expect("the frame folder is created");
        }
        Self {
            window,
            now,
            ui,
            pixels: vec![Rgb8Pixel::default(); WIDTH * HEIGHT],
            log: Vec::new(),
            dump,
        }
    }

    fn ms(&self) -> u128 {
        self.now.get().as_millis()
    }

    /// Moves the clock on by one frame. Returns whether anything had to be repainted.
    fn frame(&mut self) -> bool {
        let started = Instant::now();
        self.now.set(self.now.get() + FRAME);
        slint::platform::update_timers_and_animations();
        let ms = self.ms();
        let (pixels, log) = (&mut self.pixels, &mut self.log);
        let painted = self.window.draw_if_needed(|renderer| {
            let region = renderer.render(pixels, WIDTH);
            let (at, size) = (region.bounding_box_origin(), region.bounding_box_size());
            log.push(format!(
                "{ms:5} ms  repainted {}x{} at {},{} in {} us",
                size.width,
                size.height,
                at.x,
                at.y,
                started.elapsed().as_micros()
            ));
        });
        if !painted {
            log.push(format!("{ms:5} ms  nothing"));
        }
        painted
    }

    /// Runs frames for this long, saving every `nth` one under `name` and its time into the
    /// run. Returns how many frames repainted something.
    fn run(&mut self, time: Duration, save: Option<(&str, usize)>) -> usize {
        let (start, mut painted) = (self.now.get(), 0);
        for frame in 1.. {
            if self.now.get() >= start + time {
                break;
            }
            painted += usize::from(self.frame());
            if let Some((name, _)) = save.filter(|(_, nth)| frame % nth == 0) {
                let into = (self.now.get() - start).as_millis();
                self.save(&format!("{name}-{into:04}"));
            }
        }
        painted
    }

    /// How many bright pixels the page shows on its dark background.
    fn ink(&self) -> usize {
        self.pixels[PAGE_TOP * WIDTH..]
            .iter()
            .filter(|p| p.r.max(p.g).max(p.b) > 140)
            .count()
    }

    fn click(&mut self, x: usize, y: usize) {
        let position = LogicalPosition::new(x as f32, y as f32);
        let button = PointerEventButton::Left;
        self.window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    fn save(&self, name: &str) {
        let Some(dir) = &self.dump else { return };
        let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("png file");
        let mut encoder =
            png::Encoder::new(std::io::BufWriter::new(file), WIDTH as u32, HEIGHT as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let bytes: Vec<u8> = self.pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        encoder
            .write_header()
            .and_then(|mut writer| writer.write_image_data(&bytes))
            .expect("png written");
    }

    fn save_log(&self, name: &str) {
        if let Some(dir) = &self.dump {
            std::fs::write(dir.join(name), self.log.join("\n")).expect("log written");
        }
    }

    /// Nothing is repainted and no animation asks for another frame.
    fn is_at_rest(&mut self) -> bool {
        (0..60).all(|_| !self.frame() && !self.ui.window().has_active_animations())
    }
}

#[test]
fn orbits_after_the_opening_replays_and_stops_when_hidden() {
    let mut screen = Screen::new(true);
    let opening = Duration::from_millis(1600);
    let painted = screen.run(opening, Some(("open", 2)));
    assert!(painted > 65, "opening repainted {painted} frames");
    assert!(screen.ink() > 1500);
    let sky = &screen.pixels[PAGE_TOP * WIDTH..];
    assert!(
        sky.iter()
            .filter(|p| p.r == 0 && p.g == 0 && p.b == 0)
            .count()
            > sky.len() / 2
    );
    let landed = screen.pixels[PAGE_TOP * WIDTH..].to_vec();
    let orbit = Duration::from_millis(960);
    let frames = screen.run(orbit, Some(("orbit", 2)));
    assert!(
        (25..=32).contains(&frames),
        "orbit repainted {frames} frames"
    );
    assert!(screen.pixels[PAGE_TOP * WIDTH..] != landed);
    screen.save_log("frames.txt");
    screen.ui.set_home_paused(true);
    screen.run(Duration::from_millis(64), None);
    assert!(screen.is_at_rest());
    screen.ui.set_home_paused(false);
    assert!(screen.run(Duration::from_millis(160), None) >= 4);
    screen.click(WIDTH / 2, HEIGHT / 2);
    assert!(screen.run(opening, None) > 65);
    // Include a full six-second crossbar sweep in the preview.
    if screen.dump.is_some() {
        screen.run(Duration::from_secs(6), Some(("live", 2)));
    }

    // The chrome is always black, so a light page only comes from a theme.toml palette.
    {
        let theme = screen.ui.global::<Theme>();
        theme.set_custom_page(slint::Color::from_rgb_u8(0xf3, 0xf6, 0xfb));
        theme.set_custom_text(slint::Color::from_rgb_u8(0x1f, 0x1f, 0x1f));
        theme.set_use_custom(true);
    }
    screen.ui.set_active_tab(1);
    assert!(screen.run(opening, Some(("light", 12))) > 65);
    assert!(screen.run(orbit, Some(("day", 12))) > 20);

    screen.ui.global::<Theme>().set_use_custom(false);
    screen.ui.set_settings(SettingsData {
        home_animation: true,
        dark_mode: true,
        ..Default::default()
    });
    screen.ui.set_active_tab(2);
    assert!(screen.run(opening, Some(("search", 12))) > 55);
    assert!(screen.run(orbit, Some(("compact", 12))) > 20);

    screen.ui.set_page(Page::Web);
    screen.run(Duration::from_millis(64), None);
    assert!(screen.is_at_rest());
}

#[test]
fn blank_or_reduced_motion_never_starts_playback() {
    let mut screen = Screen::new(false);
    screen.run(Duration::from_millis(96), None);
    assert_eq!(screen.ink(), 0);
    assert!(screen.is_at_rest());
    screen.ui.set_reduced_motion(true);
    screen.ui.set_settings(SettingsData {
        home_animation: true,
        minimal_new_tab: true,
        dark_mode: true,
        ..Default::default()
    });
    screen.run(Duration::from_millis(96), None);
    assert!(screen.ink() > 1500);
    assert!(screen.is_at_rest());
}
