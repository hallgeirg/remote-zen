//! The visible picture and its inverse pointer transform share a single rect.
use eframe::egui::{Pos2, Rect, Vec2};

#[derive(Clone, Copy, PartialEq)]
pub struct Viewport {
    pub zoom: f32,
    pub editing: bool,
    center: Vec2,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            editing: false,
            center: Vec2::splat(0.5),
        }
    }
}

impl Viewport {
    /// Full, unclipped image. Overscroll is clamped independently on each axis.
    pub fn image(&self, bounds: Rect, remote: Vec2) -> Rect {
        let fit = (bounds.width() / remote.x).min(bounds.height() / remote.y);
        let size = remote * (fit * self.zoom);
        let limit = (size - bounds.size()).max(Vec2::ZERO) * 0.5;
        let offset = ((self.center - Vec2::splat(0.5)) * size).clamp(-limit, limit);
        Rect::from_center_size(bounds.center() - offset, size)
    }

    pub fn adjust(&mut self, bounds: Rect, remote: Vec2, factor: f32, start: Pos2, end: Pos2) {
        if !factor.is_finite()
            || factor <= 0.0
            || !start.is_finite()
            || !end.is_finite()
            || !bounds.is_positive()
            || remote.x <= 0.0
            || remote.y <= 0.0
        {
            return;
        }
        let before = self.image(bounds, remote);
        let anchor = (start - before.min) / before.size();
        self.zoom = (self.zoom * factor).clamp(1.0, 8.0);
        let size = self.image(bounds, remote).size();
        self.center = anchor - (end - bounds.center()) / size;
        let after = self.image(bounds, remote);
        self.center = (bounds.center() - after.min) / size;
    }
}

pub fn pixel(point: Pos2, image: Rect, remote: Vec2) -> (u16, u16) {
    let p =
        ((point - image.min) / image.size() * remote).clamp(Vec2::ZERO, remote - Vec2::splat(1.0));
    (p.x as u16, p.y as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn portrait_pinch_pan_and_reverse_from_edge() {
        let bounds = Rect::from_min_size(pos2(12.0, 42.0), vec2(360.0, 720.0));
        let remote = vec2(2400.0, 1080.0);
        let mut v = Viewport::default();
        let center = bounds.center();
        let anchor = center + vec2(90.0, 0.0);
        let pixel_before = pixel(anchor, v.image(bounds, remote), remote);
        v.adjust(bounds, remote, 2.0, anchor, center);
        assert_eq!(pixel_before, pixel(center, v.image(bounds, remote), remote));
        assert_eq!(pixel_before, (1800, 540));
        v.adjust(
            bounds,
            remote,
            40.0,
            center,
            center + vec2(10000.0, 10000.0),
        );
        assert_eq!(v.zoom, 8.0);
        assert_eq!(pixel(bounds.min, v.image(bounds, remote), remote), (0, 0));
        v.adjust(bounds, remote, 1.0, center, center - vec2(18.0, 18.0));
        assert_eq!(pixel(bounds.min, v.image(bounds, remote), remote), (15, 15));
        v.adjust(bounds, remote, 0.01, anchor, anchor);
        assert_eq!(v.zoom, 1.0);
        assert_eq!(
            v.image(bounds, remote),
            Viewport::default().image(bounds, remote)
        );
    }

    #[test]
    fn resize_preserves_zoom_and_clips_input_to_the_desktop() {
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 500.0));
        let remote = vec2(1600.0, 800.0);
        let mut v = Viewport::default();
        let point = bounds.center();
        v.adjust(bounds, remote, 2.0, point, point);
        v.adjust(bounds, remote, f32::NAN, point, point);
        let image = v.image(bounds, remote);
        assert_eq!(pixel(bounds.min, image, remote), (400, 200));
        assert_eq!(pixel(image.max, image, remote), (1599, 799));
        let resized = Rect::from_center_size(point, vec2(500.0, 1000.0));
        assert_eq!(pixel(point, v.image(resized, remote), remote), (800, 400));
    }
}
