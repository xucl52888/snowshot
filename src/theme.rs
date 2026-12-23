//! Visual design tokens shared by every self-drawn RustShot surface, plus a
//! few tiny colour / motion helpers. Keeping them in one place is what makes
//! the overlay, control bars, OCR window and pins read as one product.

pub type Rgba = [u8; 4];

// ---------------------------------------------------------------------------
// Surfaces (dark, slightly cool, two-stop vertical gradient)
// ---------------------------------------------------------------------------

/// Top stop of elevated glass surfaces (toolbar, popup panels).
pub const SURFACE_TOP: Rgba = [43, 45, 54, 252];
/// Bottom stop of elevated glass surfaces.
pub const SURFACE_BOTTOM: Rgba = [25, 26, 32, 252];
/// Sunken well (text field, OCR body, chips).
pub const SURFACE_WELL: Rgba = [17, 18, 23, 255];

// Edge lighting: a soft outer contact shadow, a crisp 1px border and a faint
// inner top highlight give dark glass its depth on arbitrary wallpapers.
pub const EDGE_BORDER: Rgba = [255, 255, 255, 38];
pub const EDGE_HIGHLIGHT: Rgba = [255, 255, 255, 26];
pub const DIVIDER: Rgba = [255, 255, 255, 24];

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

pub const TEXT_PRIMARY: Rgba = [244, 245, 250, 255];
pub const TEXT_SECONDARY: Rgba = [182, 186, 198, 255];
pub const TEXT_MUTED: Rgba = [122, 126, 139, 255];

// ---------------------------------------------------------------------------
// Accent & semantics
// ---------------------------------------------------------------------------

pub const ACCENT: Rgba = [64, 156, 255, 255];
pub const ACCENT_BRIGHT: Rgba = [132, 196, 255, 255];
pub const ACCENT_SOFT: Rgba = [64, 156, 255, 48];
pub const ACCENT_RING: Rgba = [118, 186, 255, 170];

pub const SUCCESS: Rgba = [52, 199, 89, 255];
pub const SUCCESS_BRIGHT: Rgba = [88, 222, 124, 255];
pub const DANGER: Rgba = [255, 95, 87, 255];
pub const DANGER_BRIGHT: Rgba = [255, 128, 120, 255];
pub const WARNING: Rgba = [255, 200, 44, 255];

// ---------------------------------------------------------------------------
// Interaction fills
// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// Metrics (px at 100% scaling)
// ---------------------------------------------------------------------------

pub const RADIUS_PILL: f32 = 16.0;
pub const RADIUS_PANEL: f32 = 14.0;

// ---------------------------------------------------------------------------
// Colour helpers
// ---------------------------------------------------------------------------

/// Multiply a colour's alpha by `factor` (clamped to 0..=1).
pub fn with_alpha(c: Rgba, factor: f32) -> Rgba {
    let f = factor.clamp(0.0, 1.0);
    [c[0], c[1], c[2], (c[3] as f32 * f).round().clamp(0.0, 255.0) as u8]
}

/// Replace a colour's alpha with an absolute value (`0..=255` scaled by `t`).
pub fn alpha_over(c: Rgba, t: f32) -> Rgba {
    [c[0], c[1], c[2], (255.0 * t.clamp(0.0, 1.0)).round() as u8]
}

/// Linear blend between two colours (alpha included).
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t).round() as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t).round() as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t).round() as u8,
        (a[3] as f32 + (b[3] as f32 - a[3] as f32) * t).round() as u8,
    ]
}

// ---------------------------------------------------------------------------
// Motion helpers
// ---------------------------------------------------------------------------

/// Cubic ease-out on a normalised 0..=1 progress.
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

/// Frame-rate independent exponential approach of `cur` towards `target`.
/// `tau_ms` is the time constant: after ~3·tau the value has settled.
pub fn approach(cur: f32, target: f32, dt_ms: f32, tau_ms: f32) -> f32 {
    if tau_ms <= 0.0 {
        return target;
    }
    let k = 1.0 - (-dt_ms.max(0.0) / tau_ms).exp();
    cur + (target - cur) * k
}

/// Smooth 0→1→0 pulse over `period_ms`, offset by `t_ms`.
pub fn pulse(t_ms: f32, period_ms: f32) -> f32 {
    if period_ms <= 0.0 {
        return 0.0;
    }
    let phase = (t_ms / period_ms).fract();
    0.5 - 0.5 * (phase * std::f32::consts::TAU).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_and_mix_behave() {
        assert_eq!(with_alpha([10, 20, 30, 200], 0.5), [10, 20, 30, 100]);
        assert_eq!(with_alpha([1, 2, 3, 100], 2.0), [1, 2, 3, 100]);
        assert_eq!(mix([0, 0, 0, 0], [100, 200, 50, 255], 0.5), [50, 100, 25, 128]);
    }

    #[test]
    fn easing_and_approach_settle() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!(ease_out_cubic(0.5) > 0.5);
        let mut v = 0.0;
        for _ in 0..40 {
            v = approach(v, 1.0, 16.0, 50.0);
        }
        assert!((v - 1.0).abs() < 0.01, "v={v}");
        assert!((pulse(0.0, 1000.0)).abs() < 1e-6);
        assert!((pulse(500.0, 1000.0) - 1.0).abs() < 1e-4);
    }
}
