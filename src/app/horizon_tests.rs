//! The UI drawn with no screen behind it: Slint's software renderer paints into a plain buffer,
//! on a clock the test moves by hand.

use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
#[cfg(windows)]
use slint::platform::{PointerEventButton, WindowEvent};
#[cfg(windows)]
use slint::LogicalPosition;
use slint::{PhysicalSize, Rgb8Pixel};

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
/// One frame at 60 Hz.
const FRAME: Duration = Duration::from_millis(16);
/// Rows above this belong to the tab strip and toolbar.
const PAGE_TOP: usize = 100;

struct Headless {
    window: Rc<dyn WindowAdapter>,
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
}

impl Screen {
    fn new(home_animation: bool) -> Self {
        // The software fallback reuses one buffer and repaints only what changed.
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let now = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            now: now.clone(),
        }))
        .expect("one platform per test thread");
        let ui = AppWindow::new().unwrap();
        wire_callbacks(&ui, FIRST_WINDOW, &Horizon::default());
        ui.set_settings(SettingsData {
            minimal_new_tab: true,
            home_animation,
            dark_mode: true,
            ..Default::default()
        });
        ui.show().expect("the window is shown");
        window.set_size(PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
        Self {
            window,
            now,
            ui,
            pixels: vec![Rgb8Pixel::default(); WIDTH * HEIGHT],
        }
    }

    /// Moves the clock on by one frame. Returns whether anything had to be repainted.
    fn frame(&mut self) -> bool {
        self.now.set(self.now.get() + FRAME);
        slint::platform::update_timers_and_animations();
        let pixels = &mut self.pixels;
        self.window.draw_if_needed(|renderer| {
            renderer.render(pixels, WIDTH);
        })
    }

    /// Runs frames for this long.
    fn run(&mut self, time: Duration) {
        let start = self.now.get();
        while self.now.get() < start + time {
            self.frame();
        }
    }

    /// How many bright pixels the page shows on its dark background.
    fn ink(&self) -> usize {
        self.pixels[PAGE_TOP * WIDTH..]
            .iter()
            .filter(|p| p.r.max(p.g).max(p.b) > 140)
            .count()
    }

    /// Nothing is repainted and no animation asks for another frame.
    fn is_at_rest(&mut self) -> bool {
        (0..60).all(|_| !self.frame() && !self.ui.window().has_active_animations())
    }
}

#[test]
fn blank_or_reduced_motion_never_starts_playback() {
    let mut screen = Screen::new(false);
    screen.run(Duration::from_millis(96));
    assert_eq!(screen.ink(), 0);
    assert!(screen.is_at_rest());
    screen.ui.set_reduced_motion(true);
    screen.ui.set_settings(SettingsData {
        home_animation: true,
        minimal_new_tab: true,
        dark_mode: true,
        ..Default::default()
    });
    screen.run(Duration::from_millis(96));
    assert!(screen.ink() > 1500);
    assert!(screen.is_at_rest());
    if std::env::var_os("TACHYON_SHOT_DIR").is_some() {
        example_tabs(&screen.ui);
        screen.window.set_size(PhysicalSize::new(1280, 800));
        snapshot(&screen.ui, "software");
    }
}

// Use the real UI renderer with a texture instead of a desktop window. Windows
// runners without a physical GPU can exercise the same shaders via Direct3D WARP.
#[cfg(windows)]
struct Offscreen {
    window: slint::Window,
    renderer: slint::platform::femtovg_renderer::FemtoVGWGPURenderer,
    size: Cell<PhysicalSize>,
}

#[cfg(windows)]
impl WindowAdapter for Offscreen {
    fn window(&self) -> &slint::Window {
        &self.window
    }

    fn renderer(&self) -> &dyn slint::platform::Renderer {
        &self.renderer
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }
}

#[cfg(windows)]
#[test]
fn direct3d_draws_horizon_at_display_resolution() {
    use slint::platform::femtovg_renderer::FemtoVGWGPURenderer;
    use slint::wgpu_30::wgpu;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = spin_on::spin_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) =
        spin_on::spin_on(adapter.request_device(&crate::win::ui_device(&adapter))).unwrap();
    let horizon = Horizon::gpu(device.clone(), queue.clone());
    let renderer = FemtoVGWGPURenderer::new(instance, device, queue).unwrap();
    let window = Rc::new_cyclic(|weak: &std::rc::Weak<Offscreen>| Offscreen {
        window: slint::Window::new(weak.clone()),
        renderer,
        size: Default::default(),
    });
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        now: now.clone(),
    }))
    .unwrap();
    let ui = AppWindow::new().unwrap();
    wire_callbacks(&ui, FIRST_WINDOW, &horizon);
    ui.set_settings(SettingsData {
        minimal_new_tab: true,
        home_animation: true,
        dark_mode: true,
        ..Default::default()
    });
    example_tabs(&ui);
    ui.show().unwrap();
    let draw = |scale: f32, name: &str| {
        let size = slint::LogicalSize::new(1280., 800.);
        window.size.set(size.to_physical(scale));
        window
            .window
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        window.window.dispatch_event(WindowEvent::Resized { size });
        slint::platform::update_timers_and_animations();
        snapshot(&ui, name)
    };
    let start = draw(1., "opening");
    for _ in 0..5 {
        now.set(now.get() + Duration::from_millis(100));
        slint::platform::update_timers_and_animations();
    }
    let active = draw(1., "infall");
    assert!(start.as_bytes() != active.as_bytes());
    ui.set_home_paused(true);
    now.set(now.get() + Duration::from_millis(100));
    let paused = draw(1., "paused");
    ui.set_home_paused(false);
    let advance = || {
        for _ in 0..20 {
            now.set(now.get() + Duration::from_millis(100));
            slint::platform::update_timers_and_animations();
        }
    };
    advance();
    let first = draw(1., "orbit");
    advance();
    let second = draw(1., "drift");
    // The few stars in each corner keep drifting after the opening has landed.
    for y in [PAGE_TOP, 600] {
        for x in [0, WIDTH - 200] {
            let changed = (y..y + 200)
                .filter(|row| {
                    let i = row * WIDTH + x;
                    first.as_slice()[i..i + 200] != second.as_slice()[i..i + 200]
                })
                .count();
            assert!(changed > 20, "static sky at {x},{y}");
        }
    }
    // The disk keeps visibly turning too, on a page that otherwise stays calm.
    let page = first.as_slice().iter().zip(second.as_slice());
    let moved = page
        .skip(WIDTH * PAGE_TOP)
        .filter(|(a, b)| a.r.abs_diff(b.r).max(a.b.abs_diff(b.b)) > 16)
        .count();
    let share = moved * 100 / (first.as_slice().len() - WIDTH * PAGE_TOP);
    assert!((3..12).contains(&share), "{share}% of the page moved");
    ui.set_reduced_motion(true);
    let landed = draw(1., "desktop");
    advance();
    let still = draw(1., "still");
    assert!(landed.as_bytes() == still.as_bytes());
    let bright = |pixels: &[slint::Rgba8Pixel]| {
        pixels[WIDTH * PAGE_TOP..]
            .iter()
            .filter(|p| p.b > 160)
            .count()
    };
    assert!(bright(landed.as_slice()) > bright(start.as_slice()) + 1500);
    let scaled = draw(1.25, "scaled");
    assert_eq!((scaled.width(), scaled.height()), (1600, 1000));
    let texture = |ms, width| {
        let view = HorizonView {
            width,
            height: 900,
            size: 630,
            center_y: 398,
            density: 1.,
            period: 480_000,
        };
        ui.invoke_home_frame(ms, Color::from_rgb_u8(0, 0, 0), view)
            .to_wgpu_30_texture()
            .expect("Horizon uses the window's GPU")
    };
    let target = texture(2000, 1600);
    assert_eq!((target.width(), target.height()), (1600, 900));
    assert_eq!(target, texture(2032, 1600), "reuse the frame texture");
    assert_eq!(texture(2064, 1920).width(), 1920);
    ui.set_settings(SettingsData {
        minimal_new_tab: false,
        ..ui.get_settings()
    });
    let compact = draw(1., "compact");
    assert!(bright(compact.as_slice()) > 300);
    ui.global::<Theme>()
        .set_custom_page(Color::from_rgb_u8(243, 246, 251));
    ui.global::<Theme>().set_use_custom(true);
    let day = draw(1., "day");
    assert!(day.as_slice()[PAGE_TOP * WIDTH].r > 140);
    ui.global::<Theme>().set_use_custom(false);
    let before_hide = texture(2100, 1920);
    ui.set_page(Page::Web);
    // Render the intervening page so the old animation is unmounted.
    draw(1., "away");
    assert_ne!(texture(2100, 1920), before_hide);
    // The animation must stop even if a tick was pending. Ignore the toolbar.
    let top = WIDTH * PAGE_TOP;
    assert!(active.as_slice()[top..] == paused.as_slice()[top..]);

    // Optional real-time sequence for reviewing the complete opening and orbit.
    if std::env::var_os("TACHYON_SKY_FRAMES").is_some()
        && std::env::var_os("TACHYON_SHOT_DIR").is_some()
    {
        ui.set_settings(SettingsData {
            minimal_new_tab: true,
            ..ui.get_settings()
        });
        ui.set_reduced_motion(false);
        ui.set_page(Page::NewTab);
        let size = slint::LogicalSize::new(960., 620.);
        window.size.set(size.to_physical(1.));
        window.window.dispatch_event(WindowEvent::Resized { size });
        slint::platform::update_timers_and_animations();
        snapshot(&ui, "reopened");
        // Use the same click-to-replay path as the desktop window.
        let position = LogicalPosition::new(480., 320.);
        let button = PointerEventButton::Left;
        window
            .window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        window
            .window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        for i in 0..150 {
            slint::platform::update_timers_and_animations();
            snapshot(&ui, &format!("sky-{i:03}"));
            now.set(now.get() + Duration::from_millis(40));
        }
    }
}

fn example_tabs(ui: &AppWindow) {
    ui.set_tabs(ModelRc::new(VecModel::from(vec![
        TabData {
            title: "New Tab".into(),
            page: Page::NewTab,
            ..Default::default()
        },
        TabData {
            title: "Rust Programming Language".into(),
            page: Page::Web,
            ..Default::default()
        },
    ])));
    ui.set_search_hint("Search or enter an address".into());
}

fn snapshot(ui: &AppWindow, name: &str) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let pixels = ui.window().take_snapshot().unwrap();
    if let Some(dir) = std::env::var_os("TACHYON_SHOT_DIR").map(PathBuf::from) {
        std::fs::create_dir_all(&dir).unwrap();
        let file = std::fs::File::create(dir.join(format!("{name}.png"))).unwrap();
        let mut png = png::Encoder::new(file, pixels.width(), pixels.height());
        png.set_color(png::ColorType::Rgba);
        png.set_compression(png::Compression::Fast);
        png.write_header()
            .unwrap()
            .write_image_data(pixels.as_bytes())
            .unwrap();
    }
    pixels
}
