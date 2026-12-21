//! Annotation data model and undo/redo store (no Win32 dependencies).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Rect,
    Ellipse,
    Arrow,
    Pen,
    Mosaic,
    Text,
}

impl Tool {
    pub const ALL: [Tool; 7] = [
        Tool::Select,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Arrow,
        Tool::Pen,
        Tool::Mosaic,
        Tool::Text,
    ];

    #[allow(dead_code)]
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn is_drawing(self) -> bool {
        !matches!(self, Tool::Select)
    }
}

/// sRGB colour with alpha, layout: [r, g, b, a].
pub type Rgba = [u8; 4];

pub const PALETTE: [Rgba; 6] = [
    [255, 59, 48, 255],   // red
    [255, 204, 0, 255],   // amber
    [52, 199, 89, 255],   // green
    [10, 132, 255, 255],  // blue
    [255, 255, 255, 255], // white
    [17, 17, 17, 255],    // near black
];

pub const DEFAULT_STROKE_WIDTH: f32 = 3.0;
pub const MOSAIC_BLOCK: i32 = 12;
pub const MOSAIC_BRUSH: f32 = 30.0;

#[derive(Clone, Debug)]
pub enum ShapeKind {
    Rect { x0: f32, y0: f32, x1: f32, y1: f32 },
    Ellipse { x0: f32, y0: f32, x1: f32, y1: f32 },
    Arrow { x0: f32, y0: f32, x1: f32, y1: f32 },
    Pen { points: Vec<(f32, f32)> },
    Mosaic { points: Vec<(f32, f32)> },
    Text { x: f32, y: f32, text: String, px: f32 },
}

#[derive(Clone, Debug)]
pub struct Shape {
    pub kind: ShapeKind,
    pub color: Rgba,
    pub width: f32,
}

impl Shape {
    pub fn rect(x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Rect { x0, y0, x1, y1 },
            color,
            width,
        }
    }

    pub fn ellipse(x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Ellipse { x0, y0, x1, y1 },
            color,
            width,
        }
    }

    pub fn arrow(x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Arrow { x0, y0, x1, y1 },
            color,
            width,
        }
    }

    pub fn pen(points: Vec<(f32, f32)>, color: Rgba, width: f32) -> Self {
        Self {
            kind: ShapeKind::Pen { points },
            color,
            width,
        }
    }

    pub fn mosaic(points: Vec<(f32, f32)>) -> Self {
        Self {
            kind: ShapeKind::Mosaic { points },
            color: [255, 255, 255, 255],
            width: MOSAIC_BRUSH,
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
        }
    }
}

/// Shapes committed so far, plus a redo stack. Pushing a new shape clears redo.
#[derive(Default, Debug)]
pub struct ShapeStore {
    done: Vec<Shape>,
    redo: Vec<Shape>,
}

impl ShapeStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, shape: Shape) {
        self.redo.clear();
        self.done.push(shape);
    }

    pub fn undo(&mut self) -> bool {
        match self.done.pop() {
            Some(s) => {
                self.redo.push(s);
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.redo.pop() {
            Some(s) => {
                self.done.push(s);
                true
            }
            None => false,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn shapes(&self) -> &[Shape] {
        &self.done
    }

    pub fn clear(&mut self) {
        self.done.clear();
        self.redo.clear();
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
        assert!(Tool::Rect.is_drawing());
    }
}
