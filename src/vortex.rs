//! The new tab page: the vortex in Tachyon's app icon, turning. scene.rs says what it is made of,
//! and the GPU and software renderers draw it.

#[cfg(windows)]
use slint::wgpu_30::wgpu;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod gpu;
mod scene;
mod software;

/// All windows submit on Slint's queue. Share the pipelines and static textures,
/// but give each window its own frame so two visible tabs can animate independently.
#[derive(Default)]
pub struct Vortex {
    software: Rc<Cache<software::Scene>>,
    #[cfg(windows)]
    gpu: Option<Rc<SharedGpu>>,
}

// Keep rapid tab switches warm, but don't keep several MiB per window for
// the rest of the session after opening a single new tab.
struct Cache<T> {
    last_frame: Cell<Instant>,
    value: RefCell<Option<T>>,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            last_frame: Cell::new(Instant::now()),
            value: RefCell::default(),
        }
    }
}

impl<T> Cache<T> {
    fn frame(&self) -> std::cell::RefMut<'_, Option<T>> {
        self.last_frame.set(Instant::now());
        self.value.borrow_mut()
    }

    fn trim(&self, now: Instant) {
        if now.duration_since(self.last_frame.get()) >= Duration::from_secs(8) {
            self.value.take();
        }
    }
}

#[cfg(windows)]
struct SharedGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Cache<gpu::Renderer>,
}

impl Vortex {
    #[cfg(windows)]
    pub fn gpu(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self {
            gpu: Some(Rc::new(SharedGpu {
                device,
                queue,
                renderer: Cache::default(),
            })),
            ..Self::default()
        }
    }

    pub fn trim_idle(&self) {
        let now = Instant::now();
        self.software.trim(now);
        #[cfg(windows)]
        if let Some(gpu) = &self.gpu {
            gpu.renderer.trim(now);
        }
    }

    pub fn connect(&self, ui: &crate::app::AppWindow) {
        #[cfg(windows)]
        if let Some(gpu) = self.gpu.clone() {
            ui.set_gpu_sky(true);
            let output = Rc::new(RefCell::new(None));
            let previous = output.clone();
            ui.on_release_home_frame(move || *previous.borrow_mut() = None);
            ui.on_home_frame(move |page, view| {
                // Leave the shader and its textures unallocated until a new tab actually needs them.
                let mut renderer = gpu.renderer.frame();
                let renderer = renderer.get_or_insert_with(|| {
                    gpu::Renderer::new(gpu.device.clone(), gpu.queue.clone())
                });
                renderer.frame(page, view, &mut output.borrow_mut())
            });
            return;
        }
        let software = self.software.clone();
        ui.on_home_frame(move |page, view| {
            let mut scene = software.frame();
            if scene
                .as_ref()
                .is_some_and(|s| s.page != page || s.radius != view.radius)
            {
                *scene = None;
            }
            scene
                .get_or_insert_with(|| software::Scene::new(page, view.radius))
                .draw(view.phase, view.lit)
        });
    }
}

fn is_light(page: slint::Color) -> bool {
    30 * u32::from(page.red()) + 59 * u32::from(page.green()) + 11 * u32::from(page.blue()) > 14000
}
