//! The console viewer is the only sender on the private transport stdin.
//! No viewer pixels or mouse messages pass through the worker's agent API.
use super::{B64, DecodedImage, Result, reply};
use base64::Engine as _;
use ironrdp_pdu::input::{
    fast_path::FastPathInputEvent,
    mouse::{MousePdu, PointerFlags},
};

#[derive(Debug, PartialEq)]
pub(super) enum Request {
    Audio(u32),
    Begin,
    Frame,
    Click(u16, u16),
    End,
}

impl Request {
    pub(super) fn parse(line: &str) -> Option<Self> {
        match line {
            "approval begin" => Some(Self::Begin),
            "approval frame" => Some(Self::Frame),
            "approval end" => Some(Self::End),
            _ => {
                if let Some(point) = line.strip_prefix("approval click ") {
                    let (x, y) = point.split_once(' ')?;
                    Some(Self::Click(x.parse().ok()?, y.parse().ok()?))
                } else {
                    let ms = line.parse().ok()?;
                    (100..=10000).contains(&ms).then_some(Self::Audio(ms))
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Viewer {
    open: bool,
    dirty: bool,
}

impl Viewer {
    pub(super) fn changed(&mut self) {
        self.dirty = true;
    }

    pub(super) fn begin(&mut self) {
        self.open = true;
        self.dirty = true;
    }

    pub(super) fn end(&mut self) {
        self.open = false;
    }

    pub(super) fn frame(&mut self, image: &DecodedImage) -> Result<()> {
        if !self.open || image.width() != 1280 || image.height() != 720 {
            return reply("unavailable");
        }
        if !self.dirty {
            return reply("same");
        }
        self.dirty = false;
        reply(&B64.encode(image.data()))
    }

    pub(super) fn click(
        &mut self,
        image: &DecodedImage,
        x: u16,
        y: u16,
    ) -> Option<[FastPathInputEvent; 3]> {
        // Do not apply a click to a different prompt, including the first
        // frame after Windows returns from its protected desktop.
        if !self.open || self.dirty || x >= image.width() || y >= image.height() {
            return None;
        }
        self.dirty = true;
        let mouse = |flags| {
            FastPathInputEvent::MouseEvent(MousePdu {
                flags,
                number_of_wheel_rotation_units: 0,
                x_position: x,
                y_position: y,
            })
        };
        Some([
            mouse(PointerFlags::MOVE),
            mouse(PointerFlags::LEFT_BUTTON | PointerFlags::DOWN),
            mouse(PointerFlags::LEFT_BUTTON),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_graphics::image_processing::PixelFormat;

    #[test]
    fn only_a_current_visible_frame_takes_a_click() {
        let image = DecodedImage::new(PixelFormat::RgbA32, 1280, 720);
        let mut viewer = Viewer::default();
        assert!(viewer.click(&image, 10, 10).is_none());
        viewer.begin();
        assert!(viewer.click(&image, 10, 10).is_none());
        viewer.dirty = false;
        assert!(viewer.click(&image, 1280, 0).is_none());
        assert!(viewer.click(&image, 0, 720).is_none());
        assert!(viewer.click(&image, 1279, 719).is_some());
        assert!(viewer.click(&image, 1279, 719).is_none());
        viewer.dirty = false;
        viewer.changed();
        assert!(viewer.click(&image, 10, 10).is_none());
        viewer.dirty = false;
        viewer.end();
        assert!(viewer.click(&image, 10, 10).is_none());
    }

    #[test]
    fn approval_commands_are_distinct_from_audio() {
        assert_eq!(Request::parse("1200"), Some(Request::Audio(1200)));
        assert_eq!(
            Request::parse("approval click 12 4"),
            Some(Request::Click(12, 4))
        );
        for input in [
            "0",
            "99999",
            "click 1 1",
            "approval click -1 0",
            "approval click 1 2 3",
        ] {
            assert!(Request::parse(input).is_none());
        }
    }
}
