//! Pure geometry helpers (no Win32 / no rendering dependencies, unit-testable).

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn center_x(&self) -> i32 {
        self.x + self.w / 2
    }

    /// Normalised rectangle from two arbitrary corner points (clamped by the caller).
    pub fn from_points(ax: i32, ay: i32, bx: i32, by: i32) -> Self {
        let x = ax.min(bx);
        let y = ay.min(by);
        Self {
            x,
            y,
            w: (ax - bx).abs(),
            h: (ay - by).abs(),
        }
    }

    /// Half-open containment: `[x, right) x [y, bottom)`.
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    #[allow(dead_code)]
    pub fn intersect(&self, o: &IRect) -> Option<IRect> {
        let l = self.x.max(o.x);
        let t = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        if r > l && b > t {
            Some(IRect::new(l, t, r - l, b - t))
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub fn clamp_to(&self, bounds: &IRect) -> IRect {
        let x = self.x.clamp(bounds.x, bounds.right());
        let y = self.y.clamp(bounds.y, bounds.bottom());
        let r = self.right().clamp(bounds.x, bounds.right());
        let b = self.bottom().clamp(bounds.y, bounds.bottom());
        IRect::new(x, y, r - x, b - y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

pub const ALL_HANDLES: [Handle; 8] = [
    Handle::NW,
    Handle::N,
    Handle::NE,
    Handle::E,
    Handle::SE,
    Handle::S,
    Handle::SW,
    Handle::W,
];

/// Centre point of a handle on the selection rectangle.
pub fn handle_point(sel: &IRect, h: Handle) -> (i32, i32) {
    let cx = sel.x + sel.w / 2;
    let cy = sel.y + sel.h / 2;
    let r = sel.right();
    let b = sel.bottom();
    match h {
        Handle::N => (cx, sel.y),
        Handle::S => (cx, b),
        Handle::E => (r, cy),
        Handle::W => (sel.x, cy),
        Handle::NE => (r, sel.y),
        Handle::NW => (sel.x, sel.y),
        Handle::SE => (r, b),
        Handle::SW => (sel.x, b),
    }
}

/// Which resize handle (if any) is under the cursor. Corners win over edges.
pub fn hit_handle(sel: &IRect, px: i32, py: i32, tol: i32) -> Option<Handle> {
    let corners = [Handle::NW, Handle::NE, Handle::SE, Handle::SW];
    for &h in &corners {
        let (hx, hy) = handle_point(sel, h);
        if (px - hx).abs() <= tol && (py - hy).abs() <= tol {
            return Some(h);
        }
    }
    let edges = [Handle::N, Handle::S, Handle::E, Handle::W];
    for &h in &edges {
        let (hx, hy) = handle_point(sel, h);
        if (px - hx).abs() <= tol && (py - hy).abs() <= tol {
            return Some(h);
        }
    }
    None
}

const MIN_SEL: i32 = 8;

fn clamp_i32(v: i32, lo: i32, hi: i32) -> i32 {
    v.max(lo).min(hi)
}

/// Move a rectangle without changing its size, keeping it inside `bounds`.
pub fn move_rect_clamped(orig: &IRect, dx: i32, dy: i32, bounds: &IRect) -> IRect {
    let x = clamp_i32(orig.x + dx, bounds.x, bounds.right() - orig.w);
    let y = clamp_i32(orig.y + dy, bounds.y, bounds.bottom() - orig.h);
    IRect::new(x, y, orig.w, orig.h)
}

/// Resize `orig` by dragging `handle`, keeping the opposite edge anchored.
/// Never goes below `MIN_SEL`, never leaves `bounds`.
pub fn resize_rect(orig: &IRect, handle: Handle, dx: i32, dy: i32, bounds: &IRect) -> IRect {
    let mut l = orig.x;
    let mut t = orig.y;
    let mut r = orig.right();
    let mut b = orig.bottom();

    let (affects_l, affects_r, affects_t, affects_b) = match handle {
        Handle::N => (false, false, true, false),
        Handle::S => (false, false, false, true),
        Handle::E => (false, true, false, false),
        Handle::W => (true, false, false, false),
        Handle::NE => (false, true, true, false),
        Handle::NW => (true, false, true, false),
        Handle::SE => (false, true, false, true),
        Handle::SW => (true, false, false, true),
    };

    if affects_l {
        l = clamp_i32(l + dx, bounds.x, r - MIN_SEL);
    }
    if affects_r {
        r = clamp_i32(r + dx, l + MIN_SEL, bounds.right());
    }
    if affects_t {
        t = clamp_i32(t + dy, bounds.y, b - MIN_SEL);
    }
    if affects_b {
        b = clamp_i32(b + dy, t + MIN_SEL, bounds.bottom());
    }

    IRect::new(l, t, r - l, b - t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_points_normalizes() {
        let r = IRect::from_points(50, 40, 10, 100);
        assert_eq!(r, IRect::new(10, 40, 40, 60));
        let r2 = IRect::from_points(-5, -3, -5, -3);
        assert_eq!(r2, IRect::new(-5, -3, 0, 0));
    }

    #[test]
    fn contains_is_half_open() {
        let r = IRect::new(10, 10, 20, 20);
        assert!(r.contains(10, 10));
        assert!(r.contains(29, 29));
        assert!(!r.contains(30, 29));
        assert!(!r.contains(9, 10));
    }

    #[test]
    fn intersect_and_clamp() {
        let a = IRect::new(0, 0, 100, 100);
        let b = IRect::new(50, 50, 100, 100);
        assert_eq!(a.intersect(&b), Some(IRect::new(50, 50, 50, 50)));
        assert_eq!(a.intersect(&IRect::new(200, 0, 10, 10)), None);

        let bounds = IRect::new(0, 0, 1920, 1080);
        let moved = IRect::new(1900, 1000, 100, 100).clamp_to(&bounds);
        assert_eq!(moved, IRect::new(1900, 1000, 20, 80));
    }

    #[test]
    fn hits_corner_before_edge() {
        let sel = IRect::new(100, 100, 200, 150);
        assert_eq!(hit_handle(&sel, 100, 100, 8), Some(Handle::NW));
        assert_eq!(hit_handle(&sel, 300, 175, 8), Some(Handle::E));
        assert_eq!(hit_handle(&sel, 200, 250, 8), Some(Handle::S));
        assert_eq!(hit_handle(&sel, 200, 175, 8), None);
        // far outside
        assert_eq!(hit_handle(&sel, 500, 500, 8), None);
    }

    #[test]
    fn move_is_clamped_to_bounds() {
        let bounds = IRect::new(0, 0, 1000, 800);
        let orig = IRect::new(100, 100, 200, 100);
        assert_eq!(move_rect_clamped(&orig, 50, 30, &bounds), IRect::new(150, 130, 200, 100));
        assert_eq!(move_rect_clamped(&orig, -500, -500, &bounds), IRect::new(0, 0, 200, 100));
        assert_eq!(move_rect_clamped(&orig, 5000, 5000, &bounds), IRect::new(800, 700, 200, 100));
    }

    #[test]
    fn resize_keeps_opposite_anchor_and_min_size() {
        let bounds = IRect::new(0, 0, 1000, 800);
        let orig = IRect::new(100, 100, 200, 200);

        // drag SE corner outwards
        let r = resize_rect(&orig, Handle::SE, 50, 25, &bounds);
        assert_eq!(r, IRect::new(100, 100, 250, 225));

        // drag NW corner inwards past min size -> clamps at MIN_SEL, SE stays anchored
        let r = resize_rect(&orig, Handle::NW, 500, 500, &bounds);
        assert_eq!(r.right(), 300);
        assert_eq!(r.bottom(), 300);
        assert_eq!(r.w, MIN_SEL);
        assert_eq!(r.h, MIN_SEL);

        // drag N edge far up -> stays inside bounds
        let r = resize_rect(&orig, Handle::N, 0, -500, &bounds);
        assert_eq!(r.y, 0);
        assert_eq!(r.bottom(), 300);

        // drag E edge beyond right bound -> clamped
        let r = resize_rect(&orig, Handle::E, 5000, 0, &bounds);
        assert_eq!(r.right(), 1000);
    }
}
