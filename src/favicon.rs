//! Site icons: decode the PNG that Chromium hands us, cache it per host in memory and on disk,
//! and expose it as a `slint::Image` for the tab strip, bookmarks and history.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use crate::url_input;

// Decoded pixels are much larger than the on-disk PNGs. Tabs and visible
// lists hold their own image references, so eviction never blanks an icon.
const MAX_PIXELS: usize = 1024 * 1024;
const MAX_HOSTS: usize = 512;

pub struct FaviconCache {
    dir: PathBuf,
    by_host: HashMap<String, (Image, u64)>,
    pixels: usize,
    clock: u64,
    /// Hosts we already tried and failed, so we don't retry decoding every frame.
    missing: HashSet<String>,
}

impl FaviconCache {
    pub fn new(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        Self {
            dir,
            by_host: HashMap::new(),
            pixels: 0,
            clock: 0,
            missing: HashSet::new(),
        }
    }

    fn file(&self, host: &str) -> PathBuf {
        // Hashed so odd host characters never break the path.
        // Existing cache files use this offset, distinct from the standard FNV-1a basis.
        let hash = crate::storage::fnv1a(host, 1_469_598_103_934_665_603);
        self.dir.join(format!("{hash:016x}.png"))
    }

    /// The PNG on disk with the icon for a URL's host, when there is one.
    pub fn file_of(&self, url: &str) -> Option<PathBuf> {
        let file = self.file(&url_input::host_of(url)?);
        file.is_file().then_some(file)
    }

    /// The icon for a URL's host, loading from disk on first use. `None` until one is known.
    pub fn get(&mut self, url: &str) -> Option<Image> {
        let host = url_input::host_of(url)?;
        self.clock += 1;
        if let Some((img, last)) = self.by_host.get_mut(&host) {
            *last = self.clock;
            return Some(img.clone());
        }
        if self.missing.contains(&host) {
            return None;
        }
        match std::fs::read(self.file(&host))
            .ok()
            .and_then(|bytes| decode_png(&bytes))
        {
            Some(img) => {
                self.remember(host, img.clone());
                Some(img)
            }
            None => {
                if self.missing.len() >= MAX_HOSTS {
                    self.missing.clear();
                }
                self.missing.insert(host);
                None
            }
        }
    }

    fn remember(&mut self, host: String, image: Image) {
        let pixels = |img: &Image| img.size().width as usize * img.size().height as usize;
        self.clock += 1;
        self.pixels += pixels(&image);
        if let Some((old, _)) = self.by_host.insert(host, (image, self.clock)) {
            self.pixels -= pixels(&old);
        }
        while self.pixels > MAX_PIXELS || self.by_host.len() > MAX_HOSTS {
            let oldest = self
                .by_host
                .iter()
                .min_by_key(|(_, (_, last))| *last)
                .expect("over-budget cache is nonempty")
                .0
                .clone();
            let (old, _) = self.by_host.remove(&oldest).unwrap();
            self.pixels -= pixels(&old);
        }
    }

    /// Stores a freshly fetched PNG for `url`'s host. Returns the decoded image on success.
    pub fn store(&mut self, url: &str, png_bytes: &[u8]) -> Option<Image> {
        let host = url_input::host_of(url)?;
        let img = decode_png(png_bytes)?;
        if let Err(e) = crate::paths::write_atomic(&self.file(&host), png_bytes) {
            crate::logging::log!("Could not save favicon to disk: {e}");
        }
        self.missing.remove(&host);
        self.remember(host, img.clone());
        Some(img)
    }

    /// Takes icons imported from another browser, best size first: the first one per host that
    /// decodes wins. Only for `hosts`, and never over an icon we already have, which is fresher.
    pub fn import(&mut self, icons: &[(String, Vec<u8>)], hosts: &HashSet<String>) -> usize {
        let mut added = 0;
        for (url, bytes) in icons {
            let Some(host) = url_input::host_of(url) else {
                continue;
            };
            if hosts.contains(&host) && self.get(url).is_none() && self.store(url, bytes).is_some()
            {
                added += 1;
            }
        }
        added
    }
}

/// Decodes PNG bytes into a Slint RGBA image. Handles RGBA, RGB and grayscale 8-bit PNGs.
pub fn decode_png(bytes: &[u8]) -> Option<Image> {
    let mut decoder = png::Decoder::new(bytes);
    // Expand palettes and low-bit grayscale to 8-bit channels, and 16-bit down to 8-bit, so the
    // output is always 8-bit RGB(A) or gray(+alpha).
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let (w, h) = reader.info().size();
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }
    let src = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => {
            return Some(Image::from_rgba8(
                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(src, w, h),
            ))
        }
        png::ColorType::Rgb => src
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => src
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => src.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None, // next_frame expands palettes only with a transform
    };
    if rgba.len() != (w * h * 4) as usize {
        return None;
    }
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
    Some(Image::from_rgba8(buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(size: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, size, size);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&vec![255; (size * size * 4) as usize])
            .unwrap();
        writer.finish().unwrap();
        out
    }

    #[test]
    fn reads_existing_cache_names_and_keeps_icons_when_a_write_fails() {
        let dir = crate::storage::TestDir::new();
        std::fs::write(dir.join("c87a817c5c7e8436.png"), png(16)).unwrap();
        let mut cache = FaviconCache::new(dir.to_path_buf());
        let url = "https://a.example/";
        assert_eq!(cache.get(url).unwrap().size().width, 16);

        let file = dir.join("not-a-directory");
        std::fs::write(&file, []).unwrap();
        let mut cache = FaviconCache::new(file);
        assert!(cache.get(url).is_none());
        assert!(cache.store(url, &png(32)).is_some());
        assert_eq!(cache.get(url).unwrap().size().width, 32);
        assert!(cache.file_of(url).is_none());
    }

    #[test]
    fn large_icons_evict_by_last_use_and_reload_from_disk() {
        let dir = crate::storage::TestDir::new();
        let mut cache = FaviconCache::new(dir.to_path_buf());
        let bytes = png(512);
        for i in 0..4 {
            cache
                .store(&format!("https://{i}.example"), &bytes)
                .unwrap();
        }
        cache.get("https://0.example").unwrap();
        cache.store("https://4.example", &bytes).unwrap();
        assert_eq!(cache.pixels, MAX_PIXELS);
        assert!(cache.by_host.contains_key("0.example"));
        assert!(!cache.by_host.contains_key("1.example"));
        assert_eq!(cache.get("https://1.example").unwrap().size().width, 512);
        cache.store("https://1.example", &png(16)).unwrap();
        assert_eq!(cache.pixels, 3 * 512 * 512 + 16 * 16);
        assert!(decode_png(&png(513)).is_none());
    }

    #[test]
    fn import_takes_the_best_drawable_icon_per_bookmarked_host() {
        let dir = crate::storage::TestDir::new();
        let mut cache = FaviconCache::new(dir.join("icons"));
        cache.store("https://visited.example/", &png(8));
        let hosts: HashSet<String> = ["a.example", "visited.example"].map(String::from).into();
        let icons = vec![
            // Firefox keeps SVG icons too; we cannot draw them, so the next one must be used.
            ("https://a.example/page".to_string(), b"<svg/>".to_vec()),
            ("https://a.example/".to_string(), png(32)),
            ("https://a.example/other".to_string(), png(16)),
            ("https://visited.example/".to_string(), png(32)),
            ("https://not-bookmarked.example/".to_string(), png(32)),
        ];
        assert_eq!(cache.import(&icons, &hosts), 1);
        assert_eq!(cache.get("https://a.example/x").unwrap().size().width, 32);
        // An icon Tachyon fetched itself is newer than anything in another browser's cache.
        assert_eq!(
            cache.get("https://visited.example/").unwrap().size().width,
            8
        );
        assert!(cache.get("https://not-bookmarked.example/").is_none());
    }
}
