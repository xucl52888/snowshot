//! Annotation data model and undo/redo store (no Win32 dependencies).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Rect,
    Ellipse,
    Line,
    Arrow,
    Pen,
    Highlight,
    Mosaic,
    Text,
    Number,
    Eraser,
}

impl Tool {
    pub const ALL: [Tool; 11] = [
        Tool::Select,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Line,
        Tool::Arrow,
        Tool::Pen,
        Tool::Highlight,
        Tool::Mosaic,
        Tool::Text,
        Tool::Number,
        Tool::Eraser,
    ];

    #[allow(dead_code)]
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    /// Tools that create a shape by dragging inside the selection.
    pub fn is_drawing(self) -> bool {
        !matches!(self, Tool::Select | Tool::Eraser)
    }
}

/// sRGB colour with alpha, layout: [r, g, b, a].
pub type Rgba = [u8; 4];

pub const PALETTE: [Rgba; 6] = [
    [10, 132, 255, 255],  // blue
    [52, 199, 89, 255],   // green
    [255, 204, 0, 255],   // amber
    [142, 146, 156, 255], // gray
    [255, 255, 255, 255], // white
    [255, 59, 48, 255],   // red (default)
];

/// Index of the default drawing colour (red, last swatch like the reference).
pub const DEFAULT_COLOR_INDEX: usize = 5;

pub const DEFAULT_STROKE_WIDTH: f32 = 4.0;
/// Width choices offered by the toolbar's width panel.
pub const STROKE_WIDTHS: [f32; 3] = [2.0, 4.0, 8.0];

pub const MOSAIC_BLOCK: i32 = 12;
pub const MOSAIC_BRUSH: f32 = 30.0;

pub const NUMBER_RADIUS: f32 = 14.0;
pub const NUMBER_FONT_PX: f32 = 15.0;
/// Alpha applied to the highlighter stroke (default "medium").
pub const HIGHLIGHT_ALPHA: u8 = 96;

/// Per-shape styling chosen in the contextual property bar. One flat struct
/// keeps `Shape` cheap to copy and lets every tool remember its own options
/// (each overlay session keeps one `ShapeStyle` per tool).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeStyle {
    /// Rect / Ellipse fill: 0 outline, 1 soft (≈33%), 2 solid (≈92%).
    pub fill: u8,
    /// Rect: rounded corners.
    pub round: bool,
    /// Dashed stroke (rect / ellipse / line / arrow / pen).
    pub dashed: bool,
    /// Arrow head: 0 normal, 1 large, 2 double.
    pub arrow_head: u8,
    /// Pen caps: 0 round, 1 square.
    pub cap: u8,
    /// Highlighter strength: 0 light, 1 medium, 2 strong.
    pub opacity: u8,
    /// Mosaic block size: 0 fine (8px), 1 medium (12px), 2 coarse (18px).
    pub strength: u8,
    /// Number badge size: 0 small, 1 medium, 2 large.
    pub number_size: u8,
    /// Text size bucket: 0 small (16px), 1 medium (22px), 2 large (30px).
    pub text_size: u8,
    /// Text weight (true = bold).
    pub bold: bool,
}

impl Default for ShapeStyle {
    fn default() -> Self {
        Self {
            fill: 0,
            round: false,
            dashed: false,
            arrow_head: 0,
            cap: 0,
            opacity: 1,
            strength: 1,
            number_size: 1,
            text_size: 1,
            bold: false,
        }
    }
}

impl ShapeStyle {
    /// Fill alpha for rect / ellipse; 0 = no fill.
    pub fn fill_alpha(&self) -> u8 {
        match self.fill {
            1 => 84,
            2 => 235,
            _ => 0,
        }
    }

    pub fn highlight_alpha(&self) -> u8 {
        match self.opacity {
            0 => 64,
            2 => 144,
            _ => HIGHLIGHT_ALPHA,
        }
    }

    pub fn mosaic_block(&self) -> i32 {
        match self.strength {
            0 => 8,
            2 => 18,
            _ => MOSAIC_BLOCK,
        }
    }

    pub fn number_scale(&self) -> f32 {
        match self.number_size {
            0 => 0.78,
            2 => 1.34,
            _ => 1.0,
        }
    }

    /// Default text size in px for the chosen bucket.
    pub fn text_px(&self) -> f32 {
        match self.text_size {
            0 => 16.0,
            2 => 30.0,
            _ => 22.0,
        }
    }

    pub fn text_weight(&self) -> u32 {
        if self.bold {
            700
        } else {
            400
        }
    }

    /// Closest text size bucket for an arbitrary pixel height.
    pub fn text_size_index_for(px: f32) -> u8 {
        if px <= 18.0 {
            0
        } else if px >= 26.0 {
            2
        } else {
            1
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShapeKind {
    Rect { x0: f32, y0: f32, x1: f32, y1: f32 },
    Ellipse { x0: f32, y0: f32, x1: f32, y1: f32 },
    Line { x0: f32, y0: f32, x1: f32, y1: f32 },
    Arrow { x0: f32, y0: f32, x1: f32, y1: f32 },
    Pen { points: Vec<(f32, f32)> },
    Highlight { points: Vec<(f32, f32)> },
    Mosaic { points: Vec<(f32, f32)> },
    Text { x: f32, y: f32, text: String, px: f32 },
    Number { x: f32, y: f32, n: u32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub kind: ShapeKind,
    pub color: Rgba,
    pub width: f32,
    pub style: ShapeStyle,
}

impl Shape {
    pub fn rect(x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Rect { x0, y0, x1, y1 },
            color,
            width,
            style: ShapeStyle::default(),
        }
    }

    pub fn ellipse(x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Ellipse { x0, y0, x1, y1 },
            color,
            width,
            style: ShapeStyle::default(),
        }
    }

    pub fn line(x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Line { x0, y0, x1, y1 },
            color,
            width,
            style: ShapeStyle::default(),
        }
    }

    pub fn arrow(x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Arrow { x0, y0, x1, y1 },
            color,
            width,
            style: ShapeStyle::default(),
        }
    }

    pub fn pen(points: Vec<(f32, f32)>, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Pen { points },
            color,
            width,
            style: ShapeStyle::default(),
        }
    }

    pub fn highlight(points: Vec<(f32, f32)>, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Highlight { points },
            color,
            width,
            style: ShapeStyle::default(),
        }
    }

    pub fn mosaic(points: Vec<(f32, f32)>) -> Self {
        Self {
            kind: ShapeKind::Mosaic { points },
            color: [255, 255, 255, 255],
            width: MOSAIC_BRUSH,
            style: ShapeStyle::default(),
        }
    }

    pub fn text(x: f32, y: f32, text: String, px: f32, color: Rgba) -> Self {
        Self {
            kind: ShapeKind::Text {
                x,
                y,
                text,
                px,
            },
            color,
            width: 0.0,
            style: ShapeStyle::default(),
        }
    }

    pub fn number(x: f32, y: f32, n: u32, color: Rgba) -> Self {
        Self {
            kind: ShapeKind::Number { x, y, n },
            color,
            width: 0.0,
            style: ShapeStyle::default(),
        }
    }

    /// Attach a style (builder style, used when a shape is created).
    pub fn styled(mut self, style: ShapeStyle) -> Self {
        self.style = style;
        self
    }

    /// Affine transform about `(ax, ay)`: scale by `(sx, sy)` then translate by `(dx, dy)`.
    /// Used when the selection is moved or resized so annotations follow it.
    pub fn transform(&self, ax: f32, ay: f32, sx: f32, sy: f32, dx: f32, dy: f32) -> Shape {
        let tp = |x: f32, y: f32| ((x - ax) * sx + ax + dx, (y - ay) * sy + ay + dy);
        let tpv = |pts: &[(f32, f32)]| pts.iter().map(|&(x, y)| tp(x, y)).collect::<Vec<_>>();
        let kind = match &self.kind {
            ShapeKind::Rect { x0, y0, x1, y1 } => {
                let (a, b) = (tp(*x0, *y0), tp(*x1, *y1));
                ShapeKind::Rect { x0: a.0, y0: a.1, x1: b.0, y1: b.1 }
            }
            ShapeKind::Ellipse { x0, y0, x1, y1 } => {
                let (a, b) = (tp(*x0, *y0), tp(*x1, *y1));
                ShapeKind::Ellipse { x0: a.0, y0: a.1, x1: b.0, y1: b.1 }
            }
            ShapeKind::Line { x0, y0, x1, y1 } => {
                let (a, b) = (tp(*x0, *y0), tp(*x1, *y1));
                ShapeKind::Line { x0: a.0, y0: a.1, x1: b.0, y1: b.1 }
            }
            ShapeKind::Arrow { x0, y0, x1, y1 } => {
                let (a, b) = (tp(*x0, *y0), tp(*x1, *y1));
                ShapeKind::Arrow { x0: a.0, y0: a.1, x1: b.0, y1: b.1 }
            }
            ShapeKind::Pen { points } => ShapeKind::Pen { points: tpv(points) },
            ShapeKind::Highlight { points } => ShapeKind::Highlight { points: tpv(points) },
            ShapeKind::Mosaic { points } => ShapeKind::Mosaic { points: tpv(points) },
            ShapeKind::Text { x, y, text, px } => {
                let (nx, ny) = tp(*x, *y);
                ShapeKind::Text {
                    x: nx,
                    y: ny,
                    text: text.clone(),
                    px: (*px * sy.abs()).clamp(8.0, 200.0),
                }
            }
            ShapeKind::Number { x, y, n } => {
                let (nx, ny) = tp(*x, *y);
                ShapeKind::Number { x: nx, y: ny, n: *n }
            }
        };
        Shape {
            kind,
            color: self.color,
            width: self.width,
            style: self.style,
        }
    }
}

/// Next step number for the numbering tool: highest existing number + 1.
pub fn next_number(shapes: &[Shape]) -> u32 {
    shapes
        .iter()
        .filter_map(|s| match s.kind {
            ShapeKind::Number { n, .. } => Some(n),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        + 1
}

/// Shapes committed so far plus snapshot-based undo / redo stacks.
/// Snapshots keep every mutation (add, erase, selection-follow transform) undoable
/// with a single model; shape counts per capture are small, so cloning is cheap.
#[derive(Default, Debug, Clone)]
pub struct ShapeStore {
    done: Vec<Shape>,
    undo_stack: Vec<Vec<Shape>>,
    redo_stack: Vec<Vec<Shape>>,
}

impl ShapeStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn commit(&mut self, next: Vec<Shape>) {
        let cur = std::mem::replace(&mut self.done, next);
        self.undo_stack.push(cur);
        self.redo_stack.clear();
    }

    pub fn push(&mut self, shape: Shape) {
        let mut next = self.done.clone();
        next.push(shape);
        self.commit(next);
    }

    /// Remove the shape at `idx` (topmost-first order is the caller's choice).
    pub fn remove_at(&mut self, idx: usize) -> bool {
        if idx >= self.done.len() {
            return false;
        }
        let mut next = self.done.clone();
        next.remove(idx);
        self.commit(next);
        true
    }

    /// Replace all shapes as one undoable step (no-op when unchanged).
    pub fn replace_all(&mut self, shapes: Vec<Shape>) {
        if shapes == self.done {
            return;
        }
        self.commit(shapes);
    }

    pub fn undo(&mut self) -> bool {
        match self.undo_stack.pop() {
            Some(prev) => {
                let cur = std::mem::replace(&mut self.done, prev);
                self.redo_stack.push(cur);
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.redo_stack.pop() {
            Some(next) => {
                let cur = std::mem::replace(&mut self.done, next);
                self.undo_stack.push(cur);
                true
            }
            None => false,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn shapes(&self) -> &[Shape] {
        &self.done
    }

    pub fn clear(&mut self) {
        self.done.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_roundtrip() {
        let mut s = ShapeStore::new();
        assert!(!s.undo());
        assert!(!s.redo());

        s.push(Shape::rect(0.0, 0.0, 10.0, 10.0, PALETTE[0], 3.0));
        s.push(Shape::pen(vec![(0.0, 0.0), (5.0, 5.0)], PALETTE[1], 3.0));
        assert_eq!(s.shapes().len(), 2);
        assert!(s.can_undo());
        assert!(!s.can_redo());

        assert!(s.undo());
        assert_eq!(s.shapes().len(), 1);
        assert!(s.can_redo());

        assert!(s.redo());
        assert_eq!(s.shapes().len(), 2);
        assert!(!s.can_redo());
    }

    #[test]
    fn new_shape_clears_redo() {
        let mut s = ShapeStore::new();
        s.push(Shape::rect(0.0, 0.0, 1.0, 1.0, PALETTE[0], 3.0));
        s.push(Shape::rect(0.0, 0.0, 2.0, 2.0, PALETTE[0], 3.0));
        s.undo();
        assert!(s.can_redo());
        s.push(Shape::arrow(0.0, 0.0, 9.0, 9.0, PALETTE[2], 3.0));
        assert!(!s.can_redo());
        assert_eq!(s.shapes().len(), 2);
    }

    #[test]
    fn clear_resets_both_stacks() {
        let mut s = ShapeStore::new();
        s.push(Shape::rect(0.0, 0.0, 1.0, 1.0, PALETTE[0], 3.0));
        s.undo();
        s.clear();
        assert!(!s.can_undo());
        assert!(!s.can_redo());
        assert!(s.shapes().is_empty());
    }

    #[test]
    fn tool_indices_are_stable() {
        for (i, t) in Tool::ALL.iter().enumerate() {
            assert_eq!(t.index(), i);
        }
        assert!(!Tool::Select.is_drawing());
        assert!(!Tool::Eraser.is_drawing());
        assert!(Tool::Rect.is_drawing());
        assert!(Tool::Line.is_drawing());
        assert!(Tool::Number.is_drawing());
    }

    #[test]
    fn remove_at_is_undoable() {
        let mut s = ShapeStore::new();
        let a = Shape::rect(0.0, 0.0, 10.0, 10.0, PALETTE[0], 3.0);
        let b = Shape::line(0.0, 0.0, 9.0, 9.0, PALETTE[3], 3.0);
        s.push(a.clone());
        s.push(b.clone());
        assert!(s.remove_at(0));
        assert!(!s.remove_at(5));
        assert_eq!(s.shapes(), &[b.clone()]);
        assert!(s.undo());
        assert_eq!(s.shapes(), &[a.clone(), b.clone()]);
        assert!(s.redo());
        assert_eq!(s.shapes(), &[b]);
    }

    #[test]
    fn replace_all_skips_noop_and_is_undoable() {
        let mut s = ShapeStore::new();
        let a = Shape::rect(0.0, 0.0, 10.0, 10.0, PALETTE[0], 3.0);
        s.push(a.clone());
        s.replace_all(vec![a.clone()]);
        assert_eq!(s.undo_stack.len(), 1);
        let moved = vec![a.transform(0.0, 0.0, 1.0, 1.0, 20.0, 30.0)];
        s.replace_all(moved.clone());
        assert_eq!(s.shapes(), moved.as_slice());
        assert!(s.undo());
        assert_eq!(s.shapes(), &[a]);
    }

    #[test]
    fn transform_moves_and_scales_shapes() {
        let r = Shape::rect(10.0, 20.0, 30.0, 40.0, PALETTE[0], 3.0);
        let moved = r.transform(0.0, 0.0, 1.0, 1.0, 5.0, -5.0);
        assert_eq!(
            moved.kind,
            ShapeKind::Rect { x0: 15.0, y0: 15.0, x1: 35.0, y1: 35.0 }
        );

        // Scale x2 about the top-left corner (10, 20).
        let scaled = r.transform(10.0, 20.0, 2.0, 2.0, 0.0, 0.0);
        assert_eq!(
            scaled.kind,
            ShapeKind::Rect { x0: 10.0, y0: 20.0, x1: 50.0, y1: 60.0 }
        );

        let t = Shape::text(100.0, 50.0, "hi".into(), 20.0, PALETTE[4]);
        let scaled_t = t.transform(0.0, 0.0, 1.0, 1.5, 0.0, 0.0);
        match scaled_t.kind {
            ShapeKind::Text { x, y, px, .. } => {
                assert_eq!((x, y), (100.0, 75.0));
                assert_eq!(px, 30.0);
            }
            _ => panic!("expected text"),
        }

        let pen = Shape::pen(vec![(0.0, 0.0), (10.0, 10.0)], PALETTE[1], 4.0);
        let sp = pen.transform(0.0, 0.0, 2.0, 1.0, 1.0, 1.0);
        assert_eq!(sp.kind, ShapeKind::Pen { points: vec![(1.0, 1.0), (21.0, 11.0)] });

        // Numbers keep n, only position transforms.
        let num = Shape::number(30.0, 40.0, 3, PALETTE[0]).transform(0.0, 0.0, 2.0, 2.0, 0.0, 0.0);
        assert_eq!(num.kind, ShapeKind::Number { x: 60.0, y: 80.0, n: 3 });
    }

    #[test]
    fn numbering_continues_after_max() {
        let mut shapes = vec![Shape::rect(0.0, 0.0, 1.0, 1.0, PALETTE[0], 3.0)];
        assert_eq!(next_number(&shapes), 1);
        shapes.push(Shape::number(5.0, 5.0, 1, PALETTE[0]));
        shapes.push(Shape::number(6.0, 6.0, 2, PALETTE[0]));
        assert_eq!(next_number(&shapes), 3);
        // Removing the last number reuses its slot.
        shapes.pop();
        assert_eq!(next_number(&shapes), 2);
    }
}
