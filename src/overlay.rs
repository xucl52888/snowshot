//! Full-screen capture overlay: frozen desktop + dim mask, box selection,
//! annotation editing, toolbar, width panel, inline text editor and export.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use windows_sys::core::PCWSTR;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::config::Config;
use crate::geom::{hit_handle, move_rect_clamped, resize_rect, Handle, IRect};
use crate::model::{
    next_number, Shape, ShapeKind, ShapeStore, ShapeStyle, Tool, DEFAULT_STROKE_WIDTH, PALETTE,
    STROKE_WIDTHS,
};
use crate::render::{self, BtnAction, Panel, PanelKind, PropBar, Toolbar, ToolbarFx};
use crate::text;
use crate::theme;

const OVERLAY_CLASS: &str = "RustShotOverlay";
const OVERLAY_TITLE: &str = "RustShot Overlay";
const EDIT_CLASS: &str = "EDIT";

const WM_APP_TEXT_COMMIT: u32 = WM_APP + 50;
const WM_APP_TEXT_CANCEL: u32 = WM_APP + 51;

/// Overlay motion timers (redraw happens only while something is animating).
const ANIM_TIMER_ID: usize = 1;
const ANIM_TICK_MS: u32 = 16;
const TOOLBAR_IN_MS: f32 = 190.0;
const PANEL_IN_MS: f32 = 140.0;
const PILL_MS: f32 = 170.0;
const HINT_IN_MS: f32 = 320.0;

const IDC_MSG_CROSS: PCWSTR = IDC_CROSS;
const IDC_MSG_ARROW: PCWSTR = IDC_ARROW;

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static CLASS_NAME: Vec<u16> = wide(OVERLAY_CLASS);
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Select,
    Adjust,
}

/// What should happen after the overlay window closes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseAction {
    None,
    Finish,
    Scroll(IRect),
    Ocr(IRect),
    /// Record the selection; `true` forces GIF output (tray "录制 GIF").
    Record(IRect, bool),
}

/// Hand-over requested as soon as the user finishes selecting a region.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AutoAction {
    None,
    Scroll,
    Record(bool),
}

enum Drag {
    NewSel {
        start: (i32, i32),
    },
    MoveSel {
        orig: IRect,
        start: (i32, i32),
        shapes: Vec<Shape>,
    },
    ResizeSel {
        orig: IRect,
        start: (i32, i32),
        handle: Handle,
        shapes: Vec<Shape>,
    },
    Shape,
    Erase,
}

struct TextEdit {
    hwnd: HWND,
    font: HFONT,
    x: i32,
    y: i32,
}

/// Sliding accent pill behind the active drawing tool.
#[derive(Clone, Copy)]
struct PillAnim {
    from_x: f32,
    from_w: f32,
    to_x: f32,
    to_w: f32,
    start: Instant,
}

struct Session {
    hwnd: HWND,
    sw: i32,
    sh: i32,
    /// Virtual-screen origin of the captured image.
    ox: i32,
    oy: i32,
    base: Pixmap,
    frame: Pixmap,
    present: Vec<u8>,
    stage: Stage,
    sel: Option<IRect>,
    tool: Tool,
    color_idx: usize,
    stroke: f32,
    store: ShapeStore,
    current: Option<Shape>,
    /// Preview shapes while the selection itself is being moved/resized.
    live_shapes: Option<Vec<Shape>>,
    drag: Option<Drag>,
    hover_btn: Option<usize>,
    /// Eased hover intensity per toolbar button.
    hover_amt: Vec<f32>,
    press_btn: Option<usize>,
    /// 0..=1 entrance progress of the toolbar / width panel / hint.
    appear: f32,
    panel_appear: f32,
    hint_appear: f32,
    anim_last: Instant,
    pill: Option<PillAnim>,
    /// Which popup panel (stroke width or palette) is open, if any.
    panel_kind: Option<PanelKind>,
    panel: Option<Panel>,
    hover_panel: Option<usize>,
    hover_panel_amt: Vec<f32>,
    /// Remembered property style per drawing tool (indexed like `Tool::ALL`).
    styles: [ShapeStyle; Tool::ALL.len()],
    /// Contextual property bar visibility / motion state.
    prop_open: bool,
    prop_appear: f32,
    prop_hover: Option<usize>,
    prop_hover_amt: Vec<f32>,
    prop_press: Option<usize>,
    prop_inside: bool,
    prop_bar: Option<PropBar>,
    toolbar: Option<Toolbar>,
    // P0 performance: cached stage snapshot + dirty-rect present tracking.
    cached_stage: Pixmap,
    stage_key: Option<u64>,
    prev_sel: Option<IRect>,
    prev_tb: Option<IRect>,
    prev_panel: Option<IRect>,
    prev_prop: Option<IRect>,
    prev_hint: Option<IRect>,
    prev_shape_bounds: Option<IRect>,
    full_present: bool,
    rect_buf: Vec<u8>,
    anim_timer_on: bool,
    edit: Option<TextEdit>,
    last_down: Option<(i32, i32, Instant)>,
    want_close: bool,
    action: CloseAction,
    /// Hand the selection straight over to scrolling capture / recording once it is made.
    auto_action: AutoAction,
    errors: Vec<String>,
}

pub fn is_open() -> bool {
    SESSION.with(|c| c.borrow().is_some())
}

fn register_class() -> bool {
    CLASS_NAME.with(|name| unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(overlay_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_MSG_CROSS),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc) != 0
    })
}

/// Open the overlay on top of a freshly captured desktop image.
/// `(ox, oy)` is the virtual-screen origin in physical pixels.
pub fn open(base: Pixmap, ox: i32, oy: i32) -> Result<(), String> {
    let sw = base.width() as i32;
    let sh = base.height() as i32;
    text::clear_cache();
    register_class();
    let frame = Pixmap::new(base.width(), base.height()).ok_or("无法创建画布")?;
    let cached_stage = Pixmap::new(base.width(), base.height()).ok_or("无法创建画布")?;

    let hwnd = CLASS_NAME.with(|name| unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let title = wide(OVERLAY_TITLE);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            sw,
            sh,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    });
    if hwnd.is_null() {
        return Err("无法创建覆盖窗口".into());
    }

    let mut styles = [ShapeStyle::default(); Tool::ALL.len()];
    styles[Tool::Text.index()].text_size =
        ShapeStyle::text_size_index_for(config_or_default().text_size_px);
    let session = Session {
        hwnd,
        sw,
        sh,
        ox,
        oy,
        base,
        frame,
        present: Vec::new(),
        stage: Stage::Select,
        sel: None,
        tool: Tool::Select,
        color_idx: 0,
        stroke: DEFAULT_STROKE_WIDTH,
        store: ShapeStore::new(),
        current: None,
        live_shapes: None,
        drag: None,
        hover_btn: None,
        hover_amt: Vec::new(),
        press_btn: None,
        appear: 1.0,
        panel_appear: 0.0,
        hint_appear: 0.0,
        anim_last: Instant::now(),
        pill: None,
        panel_kind: None,
        panel: None,
        hover_panel: None,
        hover_panel_amt: Vec::new(),
        styles,
        prop_open: false,
        prop_appear: 0.0,
        prop_hover: None,
        prop_hover_amt: Vec::new(),
        prop_press: None,
        prop_inside: false,
        prop_bar: None,
        toolbar: None,
        cached_stage,
        stage_key: None,
        prev_sel: None,
        prev_tb: None,
        prev_panel: None,
        prev_prop: None,
        prev_hint: None,
        prev_shape_bounds: None,
        full_present: true,
        rect_buf: Vec::new(),
        anim_timer_on: true,
        edit: None,
        last_down: None,
        want_close: false,
        action: CloseAction::None,
        auto_action: {
            let run = crate::run_opts();
            if run.scroll {
                AutoAction::Scroll
            } else if run.record {
                AutoAction::Record(false)
            } else if crate::take_tray_scroll_request() {
                AutoAction::Scroll
            } else if crate::take_tray_record_request() {
                AutoAction::Record(crate::take_tray_gif_request())
            } else {
                crate::take_tray_gif_request();
                AutoAction::None
            }
        },
        errors: Vec::new(),
    };
    SESSION.with(|c| *c.borrow_mut() = Some(session));

    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, ox, oy, sw, sh, SWP_SHOWWINDOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
        SetTimer(hwnd, ANIM_TIMER_ID, ANIM_TICK_MS, None);
    }
    SESSION.with(|c| {
        if let Some(s) = c.borrow_mut().as_mut() {
            redraw(s);
        }
    });
    crate::log(&format!("overlay open {}x{} at ({},{})", sw, sh, ox, oy));
    Ok(())
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl Session {
    fn current_style(&self) -> ShapeStyle {
        let i = self.tool.index().min(self.styles.len() - 1);
        self.styles[i]
    }

    /// Hide the property bubble immediately and reset its motion state.
    fn close_prop(&mut self) {
        self.prop_open = false;
        self.prop_appear = 0.0;
        self.prop_hover = None;
        self.prop_press = None;
        self.prop_inside = false;
        self.prop_hover_amt.clear();
        self.prop_bar = None;
    }

    /// Hide the popup panel (stroke width or palette) and reset its motion state.
    fn close_panel(&mut self) {
        self.panel_kind = None;
        self.panel = None;
        self.hover_panel = None;
        self.panel_appear = 0.0;
        self.hover_panel_amt.clear();
    }
}

fn effective_shapes(s: &Session) -> &[Shape] {
    match s.live_shapes.as_deref() {
        Some(v) => v,
        None => s.store.shapes(),
    }
}

fn expand_rect(r: IRect, m: i32, sw: i32, sh: i32) -> IRect {
    let x0 = (r.x - m).clamp(0, sw);
    let y0 = (r.y - m).clamp(0, sh);
    let x1 = (r.right() + m).clamp(0, sw);
    let y1 = (r.bottom() + m).clamp(0, sh);
    IRect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

fn union_rect(a: Option<IRect>, b: IRect) -> Option<IRect> {
    if b.w <= 0 || b.h <= 0 {
        return a;
    }
    Some(match a {
        None => b,
        Some(a) => {
            let x0 = a.x.min(b.x);
            let y0 = a.y.min(b.y);
            let x1 = a.right().max(b.right());
            let y1 = a.bottom().max(b.bottom());
            IRect::new(x0, y0, x1 - x0, y1 - y0)
        }
    })
}

fn stage_key(s: &Session, show_handles: bool) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    (s.stage == Stage::Adjust).hash(&mut h);
    match s.sel {
        Some(r) => {
            1u8.hash(&mut h);
            r.x.hash(&mut h);
            r.y.hash(&mut h);
            r.w.hash(&mut h);
            r.h.hash(&mut h);
        }
        None => 0u8.hash(&mut h),
    }
    show_handles.hash(&mut h);
    render::hash_shapes(&mut h, effective_shapes(s), s.current.as_ref());
    h.finish()
}

fn redraw(s: &mut Session) {
    if !s.anim_timer_on {
        unsafe {
            SetTimer(s.hwnd, ANIM_TIMER_ID, ANIM_TICK_MS, None);
        }
        s.anim_timer_on = true;
    }
    let show_handles = s.stage == Stage::Adjust && s.drag.is_none();
    let key = stage_key(s, show_handles);
    let stage_changed = s.full_present || s.stage_key != Some(key);

    // ---- Stage layer: base + annotations + selection chrome ----
    if stage_changed {
        render::copy_pixmap(&mut s.frame, &s.base);
        {
            let Session {
                frame,
                base,
                store,
                live_shapes,
                current,
                ..
            } = s;
            let shapes: &[Shape] = live_shapes.as_deref().unwrap_or(store.shapes());
            render::draw_shapes(frame, shapes, current.as_ref(), 0.0, 0.0, base);
        }
        if let Some(sel) = s.sel {
            render::draw_selection_chrome(&mut s.frame, &sel, show_handles);
        }
        // Keep a clean stage snapshot so UI-only frames can restore just the
        // rectangles that the previous toolbar/panel/hint painted over.
        render::copy_pixmap(&mut s.cached_stage, &s.frame);
        s.stage_key = Some(key);
    } else {
        for r in [s.prev_tb, s.prev_panel, s.prev_prop, s.prev_hint]
            .into_iter()
            .flatten()
        {
            render::copy_rect(&mut s.frame, &s.cached_stage, &expand_rect(r, 24, s.sw, s.sh));
        }
    }

    // ---- UI layer: toolbar, secondary bubble, hint ----
    if s.stage == Stage::Adjust && s.drag.is_none() && s.edit.is_none() {
        if let Some(sel) = s.sel {
            let tb = render::layout_toolbar(&sel, s.sw, s.sh);
            let pill_xy = match s.pill {
                Some(p) => {
                    let t = ((Instant::now().duration_since(p.start).as_secs_f32() * 1000.0)
                        / PILL_MS)
                        .clamp(0.0, 1.0);
                    let e = theme::ease_out_cubic(t);
                    Some((
                        p.from_x + (p.to_x - p.from_x) * e,
                        p.from_w + (p.to_w - p.from_w) * e,
                    ))
                }
                None => tb
                    .buttons
                    .iter()
                    .find(|b| b.action == BtnAction::Tool(s.tool))
                    .map(|b| (b.rect.x as f32, b.rect.w as f32)),
            };
            let e_appear = theme::ease_out_cubic(s.appear);
            let fx = ToolbarFx {
                hover: &s.hover_amt,
                pressed: if s.stage == Stage::Adjust { s.press_btn } else { None },
                selected_pill: pill_xy,
                appear: e_appear,
                lift: (1.0 - e_appear) * 10.0,
            };
            render::draw_toolbar(
                &mut s.frame,
                &tb,
                s.tool,
                s.color_idx,
                s.stroke,
                s.store.can_undo(),
                s.store.can_redo(),
                s.panel_kind,
                &fx,
            );
            if let Some(kind) = s.panel_kind {
                let pe = theme::ease_out_cubic(s.panel_appear);
                let panel = match kind {
                    PanelKind::Width => {
                        let panel = render::layout_width_panel(&tb, s.sw, s.sh);
                        render::draw_width_panel(
                            &mut s.frame,
                            &panel,
                            s.stroke,
                            &s.hover_panel_amt,
                            pe,
                            (1.0 - pe) * 6.0,
                        );
                        panel
                    }
                    PanelKind::Color => {
                        let anchor_x = tb
                            .buttons
                            .iter()
                            .find(|b| b.action == BtnAction::ColorOpen)
                            .map(|b| b.rect.x + b.rect.w / 2)
                            .unwrap_or(tb.pill.x + tb.pill.w / 2);
                        let panel = render::layout_color_panel(&tb, s.sw, s.sh, anchor_x);
                        render::draw_color_panel(
                            &mut s.frame,
                            &panel,
                            s.color_idx,
                            &s.hover_panel_amt,
                            pe,
                            (1.0 - pe) * 6.0,
                        );
                        panel
                    }
                };
                s.panel = Some(panel);
                s.prop_bar = None;
            } else {
                s.panel = None;
                let prop_visible = s.prop_open && render::prop_spec(s.tool).is_some();
                if prop_visible {
                    let anchor_x = tb
                        .buttons
                        .iter()
                        .find(|b| b.action == BtnAction::Tool(s.tool))
                        .map(|b| b.rect.x + b.rect.w / 2)
                        .unwrap_or(tb.pill.x + tb.pill.w / 2);
                    let style = s.current_style();
                    if let Some(pb) =
                        render::layout_prop_bar(&tb, s.tool, &style, s.sw, s.sh, anchor_x)
                    {
                        let pe = theme::ease_out_cubic(s.prop_appear);
                        render::draw_prop_bar(
                            &mut s.frame,
                            &pb,
                            &s.prop_hover_amt,
                            s.prop_press,
                            pe,
                            (1.0 - pe) * 4.0,
                        );
                        s.prop_bar = Some(pb);
                    } else {
                        s.prop_bar = None;
                    }
                } else {
                    s.prop_bar = None;
                }
            }
            s.toolbar = Some(tb);
        } else {
            s.toolbar = None;
            s.panel = None;
            s.prop_bar = None;
        }
    } else {
        s.toolbar = None;
        s.panel = None;
        s.prop_bar = None;
    }

    let hint_rect = if s.stage == Stage::Select && s.drag.is_none() {
        draw_hint(s)
    } else {
        None
    };

    // ---- Dirty-rect present ----
    let cur_tb = s.toolbar.as_ref().map(|tb| tb.pill);
    let cur_panel = s.panel.as_ref().map(|p| p.rect);
    let cur_prop = s.prop_bar.as_ref().map(|pb| pb.bar);
    let cur_shape_bounds = render::shapes_bounds(effective_shapes(s), s.current.as_ref());

    let sel_presence_changed = s.prev_sel.is_some() != s.sel.is_some();
    let force_full = s.full_present || sel_presence_changed;

    let (sw_, sh_) = (s.sw, s.sh);
    let mut dirty: Option<IRect> = None;
    let add = |r: IRect, m: i32, dirty: &mut Option<IRect>| {
        *dirty = union_rect(*dirty, expand_rect(r, m, sw_, sh_));
    };
    for r in [
        s.prev_tb.map(|r| (r, 24)),
        cur_tb.map(|r| (r, 24)),
        s.prev_panel.map(|r| (r, 20)),
        cur_panel.map(|r| (r, 20)),
        s.prev_prop.map(|r| (r, 24)),
        cur_prop.map(|r| (r, 24)),
        s.prev_hint.map(|r| (r, 16)),
        hint_rect.map(|r| (r, 16)),
    ]
    .into_iter()
    .flatten()
    {
        add(r.0, r.1, &mut dirty);
    }
    if stage_changed {
        for r in [s.prev_sel, s.sel]
            .into_iter()
            .flatten()
            .map(|r| (r, 36))
            .chain(
                [s.prev_shape_bounds, cur_shape_bounds]
                    .into_iter()
                    .flatten()
                    .map(|r| (r, 16)),
            )
        {
            add(r.0, r.1, &mut dirty);
        }
    }

    s.prev_sel = s.sel;
    s.prev_tb = cur_tb;
    s.prev_panel = cur_panel;
    s.prev_prop = cur_prop;
    s.prev_hint = hint_rect;
    s.prev_shape_bounds = cur_shape_bounds;
    s.full_present = false;

    let full_area = s.sw as i64 * s.sh as i64;
    let big = dirty
        .map(|d| d.w as i64 * d.h as i64 * 100 >= full_area * 60)
        .unwrap_or(false);
    if force_full || big {
        present(s);
    } else if let Some(d) = dirty {
        present_rect(s, d);
    }
    // If `dirty` is None the screen already matches `frame`: nothing to blit.
}

fn draw_hint(s: &mut Session) -> Option<IRect> {
    let e = theme::ease_out_cubic(s.hint_appear);
    if e <= 0.01 {
        return None;
    }
    const PX: f32 = 13.0;
    const CAP_PX: f32 = 12.0;
    let label_m = text::rasterize_cached("拖动框选区域", PX)?;
    let enter_m = text::rasterize_semibold("Enter", CAP_PX)?;
    let esc_m = text::rasterize_semibold("Esc", CAP_PX)?;
    let done_m = text::rasterize_cached("完成", PX)?;
    let cancel_m = text::rasterize_cached("取消", PX)?;

    let cap_h = 22.0;
    let cap_pad = 7.0;
    let enter_w = enter_m.width as f32 + cap_pad * 2.0;
    let esc_w = esc_m.width as f32 + cap_pad * 2.0;
    let (dot_w, gap, sub_gap, pad_x, row_h) = (4.0_f32, 9.0_f32, 5.0_f32, 14.0_f32, 36.0_f32);
    let content_w = label_m.width as f32
        + gap
        + dot_w
        + gap
        + enter_w
        + sub_gap
        + done_m.width as f32
        + gap
        + dot_w
        + gap
        + esc_w
        + sub_gap
        + cancel_m.width as f32;
    let w = content_w + pad_x * 2.0;
    let x = ((s.sw as f32 - w) / 2.0).max(6.0);
    let y = 20.0 - 6.0 * (1.0 - e);
    let a = e;

    // Flat info bar (SnowAir style): translucent dark fill, hairline border,
    // no drop shadow.
    render::fill_round_rect(
        &mut s.frame,
        x,
        y,
        w,
        row_h,
        10.0,
        theme::with_alpha(theme::SURFACE, 0.90 * a),
    );
    render::stroke_round_rect(
        &mut s.frame,
        x + 0.5,
        y + 0.5,
        w - 1.0,
        row_h - 1.0,
        9.5,
        1.0,
        theme::with_alpha(theme::EDGE_BORDER, a),
    );

    let cy = y + row_h / 2.0;
    let mut cx = x + pad_x;
    let blend = |frame: &mut Pixmap, m: &text::TextMask, mx: f32, color: [u8; 4]| {
        render::blend_mask(
            frame,
            m,
            mx.round() as i32,
            (cy - m.height as f32 / 2.0).round() as i32,
            color,
        );
    };
    let dot = |frame: &mut Pixmap, at: f32| {
        render::fill_round_rect(
            frame,
            at,
            cy - dot_w / 2.0,
            dot_w,
            dot_w,
            dot_w / 2.0,
            theme::with_alpha(theme::TEXT_MUTED, a),
        );
    };

    // 1) leading label
    blend(&mut s.frame, &label_m, cx, theme::with_alpha(theme::TEXT_SECONDARY, a));
    cx += label_m.width as f32 + gap;

    // 2) [Enter] 完成
    dot(&mut s.frame, cx);
    cx += dot_w + gap;
    let cap_y = cy - cap_h / 2.0;
    render::fill_round_rect(&mut s.frame, cx, cap_y + 1.0, enter_w, cap_h, 6.0, [0, 0, 0, (90.0 * a) as u8]);
    render::fill_round_rect(&mut s.frame, cx, cap_y, enter_w, cap_h, 6.0, [255, 255, 255, (30.0 * a) as u8]);
    render::stroke_round_rect(
        &mut s.frame,
        cx + 0.5,
        cap_y + 0.5,
        enter_w - 1.0,
        cap_h - 1.0,
        5.5,
        1.0,
        [255, 255, 255, (48.0 * a) as u8],
    );
    blend(&mut s.frame, &enter_m, cx + cap_pad, theme::with_alpha(theme::TEXT_PRIMARY, a));
    cx += enter_w + sub_gap;
    blend(&mut s.frame, &done_m, cx, theme::with_alpha(theme::TEXT_SECONDARY, a));
    cx += done_m.width as f32 + gap;

    // 3) [Esc] 取消
    dot(&mut s.frame, cx);
    cx += dot_w + gap;
    render::fill_round_rect(&mut s.frame, cx, cap_y + 1.0, esc_w, cap_h, 6.0, [0, 0, 0, (90.0 * a) as u8]);
    render::fill_round_rect(&mut s.frame, cx, cap_y, esc_w, cap_h, 6.0, [255, 255, 255, (30.0 * a) as u8]);
    render::stroke_round_rect(
        &mut s.frame,
        cx + 0.5,
        cap_y + 0.5,
        esc_w - 1.0,
        cap_h - 1.0,
        5.5,
        1.0,
        [255, 255, 255, (48.0 * a) as u8],
    );
    blend(&mut s.frame, &esc_m, cx + cap_pad, theme::with_alpha(theme::TEXT_PRIMARY, a));
    cx += esc_w + sub_gap;
    blend(&mut s.frame, &cancel_m, cx, theme::with_alpha(theme::TEXT_SECONDARY, a));
    Some(IRect::new(
        x.floor() as i32,
        y.floor() as i32,
        w.ceil() as i32,
        row_h.ceil() as i32,
    ))
}

/// Advance every overlay animation by one timer tick. Returns true when the
/// frame needs repainting.
fn tick_motion(s: &mut Session) -> bool {
    let now = Instant::now();
    let dt = now.duration_since(s.anim_last).as_secs_f32() * 1000.0;
    s.anim_last = now;
    if dt <= 0.0 {
        return false;
    }
    let mut changed = false;

    if s.stage == Stage::Select && s.hint_appear < 1.0 {
        s.hint_appear = (s.hint_appear + dt / HINT_IN_MS).min(1.0);
        changed = true;
    }

    if s.stage == Stage::Adjust && s.drag.is_none() && s.edit.is_none() {
        if s.appear < 1.0 {
            s.appear = (s.appear + dt / TOOLBAR_IN_MS).min(1.0);
            changed = true;
        }
        if s.panel_kind.is_some() && s.panel_appear < 1.0 {
            s.panel_appear = (s.panel_appear + dt / PANEL_IN_MS).min(1.0);
            changed = true;
        }
        if s.prop_open && s.panel_kind.is_none() && s.prop_appear < 1.0 {
            s.prop_appear = (s.prop_appear + dt / PANEL_IN_MS).min(1.0);
            changed = true;
        }
    }
    if s.panel_kind.is_none() && s.panel_appear != 0.0 {
        s.panel_appear = 0.0;
    }
    if !s.prop_open {
        s.prop_appear = 0.0;
    }

    // Ease hover intensity per toolbar button.
    let n = s.toolbar.as_ref().map(|t| t.buttons.len()).unwrap_or(0);
    if s.hover_amt.len() != n {
        s.hover_amt.resize(n, 0.0);
        changed = true;
    }
    for i in 0..n {
        let target = if s.hover_btn == Some(i) { 1.0 } else { 0.0 };
        let cur = s.hover_amt[i];
        if (cur - target).abs() > 0.002 {
            let next = theme::approach(cur, target, dt, 46.0);
            s.hover_amt[i] = if (next - target).abs() < 0.004 { target } else { next };
            changed = true;
        }
    }

    // Ease hover intensity per popup panel button (width or palette chips).
    let pm = if s.panel_kind.is_some() {
        s.panel.as_ref().map(|p| p.buttons.len()).unwrap_or(0)
    } else {
        0
    };
    if s.hover_panel_amt.len() != pm {
        s.hover_panel_amt.resize(pm, 0.0);
        changed = true;
    }
    for i in 0..pm {
        let target = if s.hover_panel == Some(i) { 1.0 } else { 0.0 };
        let cur = s.hover_panel_amt[i];
        if (cur - target).abs() > 0.002 {
            let next = theme::approach(cur, target, dt, 40.0);
            s.hover_panel_amt[i] = if (next - target).abs() < 0.004 { target } else { next };
            changed = true;
        }
    }

    // Ease hover intensity per property-bar chip.
    let pn = s
        .prop_bar
        .as_ref()
        .filter(|_| s.prop_open && s.panel_kind.is_none())
        .map(|p| p.buttons.len())
        .unwrap_or(0);
    if s.prop_hover_amt.len() != pn {
        s.prop_hover_amt.resize(pn, 0.0);
        changed = true;
    }
    for i in 0..pn {
        let target = if s.prop_hover == Some(i) { 1.0 } else { 0.0 };
        let cur = s.prop_hover_amt[i];
        if (cur - target).abs() > 0.002 {
            let next = theme::approach(cur, target, dt, 40.0);
            s.prop_hover_amt[i] = if (next - target).abs() < 0.004 { target } else { next };
            changed = true;
        }
    }

    if let Some(p) = s.pill {
        if now.duration_since(p.start).as_secs_f32() * 1000.0 >= PILL_MS {
            s.pill = None;
        }
        // Keep ticking while the pill slides, and repaint once more on the
        // frame where it is cleared.
        changed = true;
    }
    changed
}

fn present(s: &mut Session) {
    render::to_bgra(&s.frame, &mut s.present);
    blit_bgra(s.hwnd, &s.present, s.sw, s.sh, 0, 0);
}

fn present_rect(s: &mut Session, rect: IRect) {
    let (x, y, w, h) = render::to_bgra_rect_packed(&s.frame, &mut s.rect_buf, &rect);
    if w <= 0 || h <= 0 {
        return;
    }
    blit_bgra(s.hwnd, &s.rect_buf, w, h, x, y);
}

/// Blit a tightly-packed top-down BGRA buffer (`w`×`h`) to `(dx, dy)`.
fn blit_bgra(hwnd: HWND, buf: &[u8], w: i32, h: i32, dx: i32, dy: i32) {
    if w <= 0 || h <= 0 || buf.len() < (w as usize) * (h as usize) * 4 {
        return;
    }
    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let hdc = GetDC(hwnd);
        if !hdc.is_null() {
            StretchDIBits(
                hdc,
                dx,
                dy,
                w,
                h,
                0,
                0,
                w,
                h,
                buf.as_ptr() as *const c_void,
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            ReleaseDC(hwnd, hdc);
        }
    }
}

/// Blit an opaque RGBA pixmap onto a window's client area via GDI.
pub fn present_pixmap(hwnd: HWND, pix: &Pixmap, buf: &mut Vec<u8>) {
    let w = pix.width() as i32;
    let h = pix.height() as i32;
    render::to_bgra(pix, buf);
    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let hdc = GetDC(hwnd);
        if !hdc.is_null() {
            StretchDIBits(
                hdc,
                0,
                0,
                w,
                h,
                0,
                0,
                w,
                h,
                buf.as_ptr() as *const c_void,
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            ReleaseDC(hwnd, hdc);
        }
    }
}

// ---------------------------------------------------------------------------
// State helpers
// ---------------------------------------------------------------------------

fn clamp_pt(x: i32, y: i32, sw: i32, sh: i32) -> (i32, i32) {
    (x.clamp(0, sw), y.clamp(0, sh))
}

fn cursor_pos(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn config_or_default() -> Config {
    crate::CONFIG.get().cloned().unwrap_or_default()
}

/// Complete the capture: export the selection and hand it to the shared
/// delivery pipeline (clipboard / PNG / history / pin). When OCR mode is active
/// the selection is routed to the OCR handler instead.
/// Returns true when the overlay should close.
fn finish(s: &mut Session, pin_after: bool) -> bool {
    if s.edit.is_some() {
        commit_edit(s);
    }
    let Some(sel) = s.sel else {
        return false;
    };
    if sel.w < 2 || sel.h < 2 {
        return false;
    }
    let run = crate::run_opts();
    if run.ocr {
        s.action = CloseAction::Ocr(sel);
        return true;
    }
    let shapes: Vec<Shape> = effective_shapes(s).to_vec();
    let Some(out) = render::export_pixmap(&s.base, &sel, &shapes) else {
        s.errors.push("导出图片失败".into());
        return false;
    };
    let cfg = config_or_default();
    crate::deliver::deliver_image(
        out,
        &cfg,
        &run,
        pin_after,
        s.ox + sel.x + 12,
        s.oy + sel.y + 12,
        &mut s.errors,
    );
    s.action = CloseAction::Finish;
    true
}

fn make_shape(tool: Tool, x: i32, y: i32, color: [u8; 4], stroke: f32) -> Option<Shape> {
    let (fx, fy) = (x as f32, y as f32);
    Some(match tool {
        Tool::Rect => Shape::rect(fx, fy, fx, fy, color, stroke),
        Tool::Ellipse => Shape::ellipse(fx, fy, fx, fy, color, stroke),
        Tool::Line => Shape::line(fx, fy, fx, fy, color, stroke),
        Tool::Arrow => Shape::arrow(fx, fy, fx, fy, color, stroke),
        Tool::Pen => Shape::pen(vec![(fx, fy)], color, stroke),
        Tool::Highlight => Shape::highlight(vec![(fx, fy)], color, stroke),
        Tool::Mosaic => Shape::mosaic(vec![(fx, fy)]),
        Tool::Text | Tool::Number | Tool::Eraser | Tool::Select => return None,
    })
}

fn push_point(points: &mut Vec<(f32, f32)>, fx: f32, fy: f32) {
    let last = points.last().copied().unwrap_or((fx, fy));
    let dx = last.0 - fx;
    let dy = last.1 - fy;
    if dx * dx + dy * dy >= 4.0 {
        points.push((fx, fy));
    }
}

fn update_shape(shape: &mut Shape, x: i32, y: i32) {
    let (fx, fy) = (x as f32, y as f32);
    match &mut shape.kind {
        ShapeKind::Rect { x1, y1, .. }
        | ShapeKind::Ellipse { x1, y1, .. }
        | ShapeKind::Line { x1, y1, .. }
        | ShapeKind::Arrow { x1, y1, .. } => {
            *x1 = fx;
            *y1 = fy;
        }
        ShapeKind::Pen { points }
        | ShapeKind::Highlight { points }
        | ShapeKind::Mosaic { points } => push_point(points, fx, fy),
        ShapeKind::Text { .. } | ShapeKind::Number { .. } => {}
    }
}

/// Eraser: remove the topmost shape touched by `(x, y)` (one undo step each).
fn erase_at(s: &mut Session, x: i32, y: i32) {
    let (fx, fy) = (x as f32, y as f32);
    if let Some(idx) = s
        .store
        .shapes()
        .iter()
        .rposition(|sh| render::hit_shape(sh, fx, fy, 2.0))
    {
        if s.store.remove_at(idx) {
            crate::log(&format!("erased shape #{idx}"));
            redraw(s);
        }
    }
}

// ---------------------------------------------------------------------------
// Text editor (child EDIT control, IME friendly)
// ---------------------------------------------------------------------------

fn start_text_edit(s: &mut Session, x: i32, y: i32) {
    if s.edit.is_some() {
        return;
    }
    let px = s.styles[Tool::Text.index()].text_px().round().max(10.0) as i32;
    let edit_w = (px * 12).clamp(220, (s.sw - 20).max(120));
    let edit_h = px + 14;
    let ex = x.clamp(0, (s.sw - edit_w).max(0));
    let ey = y.clamp(0, (s.sh - edit_h).max(0));

    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let edit_cls = wide(EDIT_CLASS);
        let style: u32 = WS_CHILD | WS_VISIBLE | (ES_AUTOHSCROLL as u32);
        let hwnd = CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            wide("").as_ptr(),
            style,
            ex,
            ey,
            edit_w,
            edit_h,
            s.hwnd,
            null_mut(),
            hinstance,
            null_mut(),
        );
        if hwnd.is_null() {
            s.errors.push("无法创建文字输入框".into());
            return;
        }
        let face = wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -px,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        );
        if !font.is_null() {
            SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
        }
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, edit_wndproc as *const () as usize as isize);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, prev);

        s.edit = Some(TextEdit {
            hwnd,
            font,
            x: ex,
            y: ey,
        });
        s.hover_btn = None;
        SetFocus(hwnd);
    }
}

fn commit_edit(s: &mut Session) {
    let Some(edit) = s.edit.take() else {
        return;
    };
    unsafe {
        let mut buf = vec![0u16; 1024];
        let n = GetWindowTextW(edit.hwnd, buf.as_mut_ptr(), buf.len() as i32);
        let text_str = if n > 0 {
            String::from_utf16_lossy(&buf[..n as usize]).trim().to_string()
        } else {
            String::new()
        };
        DestroyWindow(edit.hwnd);
        if !edit.font.is_null() {
            DeleteObject(edit.font as HGDIOBJ);
        }
        SetFocus(s.hwnd);
        if !text_str.is_empty() {
            let color = PALETTE[s.color_idx.min(PALETTE.len() - 1)];
            let style = s.styles[Tool::Text.index()];
            s.store.push(
                Shape::text(edit.x as f32, edit.y as f32, text_str, style.text_px(), color)
                    .styled(style),
            );
        }
    }
    redraw(s);
}

fn cancel_edit(s: &mut Session) {
    let Some(edit) = s.edit.take() else {
        return;
    };
    unsafe {
        DestroyWindow(edit.hwnd);
        if !edit.font.is_null() {
            DeleteObject(edit.font as HGDIOBJ);
        }
        SetFocus(s.hwnd);
    }
    redraw(s);
}

unsafe extern "system" fn edit_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN {
        let vk = wparam as u32;
        if vk == VK_RETURN as u32 {
            let parent = GetParent(hwnd);
            SendMessageW(parent, WM_APP_TEXT_COMMIT, 0, 0);
            return 0;
        }
        if vk == VK_ESCAPE as u32 {
            let parent = GetParent(hwnd);
            SendMessageW(parent, WM_APP_TEXT_CANCEL, 0, 0);
            return 0;
        }
    }
    let prev = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if prev != 0 {
        let f: WNDPROC = std::mem::transmute(prev);
        if let Some(f) = f {
            return f(hwnd, msg, wparam, lparam);
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// ---------------------------------------------------------------------------
// Mouse / keyboard handlers (always called with a &mut Session)
// ---------------------------------------------------------------------------

fn on_lbutton_down(s: &mut Session, x: i32, y: i32) {
    if s.edit.is_some() {
        commit_edit(s);
        return;
    }

    // 1) The popup panel (stroke width / palette) floats above the toolbar,
    //    so it gets the first hit test; clicks on its chrome are swallowed.
    if s.stage == Stage::Adjust && s.panel_kind.is_some() {
        if let Some(panel) = s.panel.as_ref() {
            if panel.rect.contains(x, y) {
                if let Some(idx) = render::hit_panel(panel, x, y) {
                    click_panel(s, idx);
                }
                return;
            }
        }
    }

    // 2) Contextual property bar floats above the toolbar as well; clicks on
    //    its chrome are swallowed, clicks on a chip change the tool style.
    if s.stage == Stage::Adjust && s.panel_kind.is_none() && s.prop_open {
        let hit = s.prop_bar.as_ref().filter(|pb| pb.bar.contains(x, y)).map(|pb| {
            (render::hit_prop_bar(pb, x, y), pb.bar)
        });
        if let Some((chip, _)) = hit {
            if let Some(idx) = chip {
                s.prop_press = Some(idx);
                click_prop(s, idx);
            }
            return;
        }
    }

    // 3) Toolbar buttons.
    if s.stage == Stage::Adjust {
        if let Some(idx) = s.toolbar.as_ref().and_then(|tb| render::hit_toolbar(tb, x, y)) {
            s.press_btn = Some(idx);
            click_button(s, idx);
            return;
        }
    }
    s.press_btn = None;

    // 3) Any other click dismisses an open popup panel and proceeds normally.
    if s.panel_kind.is_some() {
        s.close_panel();
        redraw(s);
    }

    let now = Instant::now();
    let is_double = matches!(
        s.last_down,
        Some((lx, ly, t)) if now.duration_since(t) < Duration::from_millis(350)
            && (lx - x).abs() < 5 && (ly - y).abs() < 5
    );
    s.last_down = Some((x, y, now));

    match s.stage {
        Stage::Select => {
            let (px, py) = clamp_pt(x, y, s.sw, s.sh);
            s.sel = Some(IRect::new(px, py, 0, 0));
            s.drag = Some(Drag::NewSel { start: (px, py) });
            s.hover_btn = None;
            s.toolbar = None;
            s.pill = None;
            s.panel = None;
            s.press_btn = None;
            s.hover_amt.clear();
            s.close_prop();
            unsafe {
                SetCapture(s.hwnd);
            }
        }
        Stage::Adjust => {
            let Some(sel) = s.sel else {
                return;
            };
            if s.tool == Tool::Select {
                let handle = hit_handle(&sel, x, y, 9);
                if is_double && handle.is_none() && sel.contains(x, y) {
                    if finish(s, false) {
                        s.want_close = true;
                    }
                    return;
                }
                if let Some(h) = handle {
                    s.drag = Some(Drag::ResizeSel {
                        orig: sel,
                        start: (x, y),
                        handle: h,
                        shapes: s.store.shapes().to_vec(),
                    });
                    unsafe {
                        SetCapture(s.hwnd);
                    }
                } else if sel.contains(x, y) {
                    s.drag = Some(Drag::MoveSel {
                        orig: sel,
                        start: (x, y),
                        shapes: s.store.shapes().to_vec(),
                    });
                    unsafe {
                        SetCapture(s.hwnd);
                    }
                } else {
                    // Dragging outside the selection starts a brand new one.
                    let (px, py) = clamp_pt(x, y, s.sw, s.sh);
                    s.sel = Some(IRect::new(px, py, 0, 0));
                    s.stage = Stage::Select;
                    s.store.clear();
                    s.current = None;
                    s.live_shapes = None;
                    s.toolbar = None;
                    s.pill = None;
                    s.press_btn = None;
                    s.hover_amt.clear();
                    s.close_prop();
                    s.drag = Some(Drag::NewSel { start: (px, py) });
                    unsafe {
                        SetCapture(s.hwnd);
                    }
                }
            } else if sel.contains(x, y) {
                match s.tool {
                    Tool::Text => start_text_edit(s, x, y),
                    Tool::Number => {
                        let color = PALETTE[s.color_idx.min(PALETTE.len() - 1)];
                        let n = next_number(s.store.shapes());
                        let style = s.current_style();
                        s.store.push(Shape::number(x as f32, y as f32, n, color).styled(style));
                        redraw(s);
                    }
                    Tool::Eraser => {
                        s.drag = Some(Drag::Erase);
                        unsafe {
                            SetCapture(s.hwnd);
                        }
                        erase_at(s, x, y);
                    }
                    _ => {
                        let color = PALETTE[s.color_idx.min(PALETTE.len() - 1)];
                        let style = s.current_style();
                        s.current = make_shape(s.tool, x, y, color, s.stroke)
                            .map(|shape| shape.styled(style));
                        s.drag = Some(Drag::Shape);
                        unsafe {
                            SetCapture(s.hwnd);
                        }
                    }
                }
            }
        }
    }
}

fn on_mouse_move(s: &mut Session, x: i32, y: i32) {
    // Hover highlight when idle over the width panel / toolbar.
    if s.stage == Stage::Adjust && s.drag.is_none() && s.edit.is_none() {
        let panel_idx = if s.panel_kind.is_some() {
            s.panel.as_ref().and_then(|p| render::hit_panel(p, x, y))
        } else {
            None
        };
        let prop_inside = s.panel_kind.is_none()
            && s.prop_bar.as_ref().map(|pb| pb.bar.contains(x, y)).unwrap_or(false);
        let prop_idx = if prop_inside {
            s.prop_bar.as_ref().and_then(|pb| render::hit_prop_bar(pb, x, y))
        } else {
            None
        };
        let btn_idx = if panel_idx.is_some() || prop_inside {
            None
        } else {
            s.toolbar.as_ref().and_then(|tb| render::hit_toolbar(tb, x, y))
        };
        if panel_idx != s.hover_panel
            || prop_idx != s.prop_hover
            || prop_inside != s.prop_inside
            || btn_idx != s.hover_btn
        {
            s.hover_panel = panel_idx;
            s.prop_hover = prop_idx;
            s.prop_inside = prop_inside;
            s.hover_btn = btn_idx;
            redraw(s);
        }
        return;
    }

    let Some(drag) = s.drag.take() else {
        return;
    };
    match drag {
        Drag::NewSel { start } => {
            let (px, py) = clamp_pt(x, y, s.sw, s.sh);
            s.sel = Some(IRect::from_points(start.0, start.1, px, py));
            s.drag = Some(Drag::NewSel { start });
            redraw(s);
        }
        Drag::MoveSel { orig, start, shapes } => {
            let bounds = IRect::new(0, 0, s.sw, s.sh);
            let next = move_rect_clamped(&orig, x - start.0, y - start.1, &bounds);
            let dx = (next.x - orig.x) as f32;
            let dy = (next.y - orig.y) as f32;
            s.sel = Some(next);
            s.live_shapes = if dx == 0.0 && dy == 0.0 {
                None
            } else {
                Some(
                    shapes
                        .iter()
                        .map(|sh| sh.transform(0.0, 0.0, 1.0, 1.0, dx, dy))
                        .collect(),
                )
            };
            s.drag = Some(Drag::MoveSel { orig, start, shapes });
            redraw(s);
        }
        Drag::ResizeSel {
            orig,
            start,
            handle,
            shapes,
        } => {
            let bounds = IRect::new(0, 0, s.sw, s.sh);
            let next = resize_rect(&orig, handle, x - start.0, y - start.1, &bounds);
            let sx = next.w as f32 / orig.w.max(1) as f32;
            let sy = next.h as f32 / orig.h.max(1) as f32;
            let affects_left = matches!(handle, Handle::W | Handle::NW | Handle::SW);
            let affects_top = matches!(handle, Handle::N | Handle::NW | Handle::NE);
            let ax = if affects_left { orig.right() as f32 } else { orig.x as f32 };
            let ay = if affects_top { orig.bottom() as f32 } else { orig.y as f32 };
            s.sel = Some(next);
            s.live_shapes = if (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4 {
                None
            } else {
                Some(
                    shapes
                        .iter()
                        .map(|sh| sh.transform(ax, ay, sx, sy, 0.0, 0.0))
                        .collect(),
                )
            };
            s.drag = Some(Drag::ResizeSel {
                orig,
                start,
                handle,
                shapes,
            });
            redraw(s);
        }
        Drag::Shape => {
            if let Some(sel) = s.sel {
                let (px, py) = clamp_pt(x, y, s.sw, s.sh);
                if sel.contains(px, py) {
                    if let Some(cur) = s.current.as_mut() {
                        update_shape(cur, px, py);
                        redraw(s);
                    }
                }
            }
            s.drag = Some(Drag::Shape);
        }
        Drag::Erase => {
            let (px, py) = clamp_pt(x, y, s.sw, s.sh);
            s.drag = Some(Drag::Erase);
            erase_at(s, px, py);
        }
    }
}

fn on_lbutton_up(s: &mut Session, x: i32, y: i32) {
    if s.press_btn.is_some() || s.prop_press.is_some() {
        s.press_btn = None;
        s.prop_press = None;
        redraw(s);
    }
    let Some(drag) = s.drag.take() else {
        return;
    };
    unsafe {
        ReleaseCapture();
    }
    let (px, py) = clamp_pt(x, y, s.sw, s.sh);
    match drag {
        Drag::NewSel { start } => {
            let r = IRect::from_points(start.0, start.1, px, py);
            if r.w >= 6 && r.h >= 6 {
                s.sel = Some(r);
                if s.auto_action != AutoAction::None {
                    // Scroll capture / recording auto-start: hand the selection over.
                    let act = std::mem::replace(&mut s.auto_action, AutoAction::None);
                    s.action = match act {
                        AutoAction::Scroll => CloseAction::Scroll(r),
                        AutoAction::Record(gif) => CloseAction::Record(r, gif),
                        AutoAction::None => CloseAction::None,
                    };
                    s.want_close = true;
                    return;
                }
                s.stage = Stage::Adjust;
                s.store.clear();
                s.current = None;
                s.live_shapes = None;
                s.tool = Tool::Select;
                s.hover_btn = None;
                s.press_btn = None;
                s.pill = None;
                s.appear = 0.0;
                s.panel_kind = None;
                s.panel = None;
                s.hover_panel = None;
                s.panel_appear = 0.0;
                s.hover_amt.clear();
                s.hover_panel_amt.clear();
                s.close_prop();
                s.anim_last = Instant::now();
            } else {
                s.sel = None;
                s.stage = Stage::Select;
                s.toolbar = None;
            }
            redraw(s);
        }
        Drag::MoveSel { .. } | Drag::ResizeSel { .. } => {
            // Commit the transformed annotations as a single undoable step.
            if let Some(shapes) = s.live_shapes.take() {
                s.store.replace_all(shapes);
            }
            s.hover_btn = None;
            redraw(s);
        }
        Drag::Shape => {
            if let Some(cur) = s.current.take() {
                s.store.push(cur);
            }
            redraw(s);
        }
        Drag::Erase => {
            // Repaint so the toolbar (hidden while dragging) comes back immediately.
            s.hover_btn = None;
            redraw(s);
        }
    }
}

fn click_button(s: &mut Session, idx: usize) {
    let Some(btn) = s.toolbar.as_ref().and_then(|tb| tb.buttons.get(idx)).copied() else {
        return;
    };
    match btn.action {
        BtnAction::Tool(t) => {
            let old_tool = s.tool;
            let same = old_tool == t;
            s.tool = t;
            s.close_panel();
            s.hover_btn = Some(idx);
            if same {
                // Clicking the active tool again folds / unfolds its property bar.
                if render::prop_spec(t).is_some() {
                    let opening = !s.prop_open;
                    s.close_prop();
                    s.prop_open = opening;
                } else {
                    s.close_prop();
                }
                redraw(s);
                return;
            }
            // Selecting another tool opens its property bar (if it has options).
            s.close_prop();
            s.prop_open = render::prop_spec(t).is_some();
            // Slide the accent pill from the previous tool to the new one.
            if old_tool != t {
                let rect_of = |tool: Tool| {
                    s.toolbar.as_ref().and_then(|tb| {
                        tb.buttons
                            .iter()
                            .find(|b| b.action == BtnAction::Tool(tool))
                            .map(|b| (b.rect.x as f32, b.rect.w as f32))
                    })
                };
                s.pill = match (rect_of(old_tool), rect_of(t)) {
                    (Some((fx, fw)), Some((tx, tw))) => Some(PillAnim {
                        from_x: fx,
                        from_w: fw,
                        to_x: tx,
                        to_w: tw,
                        start: Instant::now(),
                    }),
                    _ => None,
                };
            }
            redraw(s);
        }
        BtnAction::ColorOpen => {
            let opening = s.panel_kind != Some(PanelKind::Color);
            s.close_panel();
            s.hover_btn = Some(idx);
            if opening {
                s.panel_kind = Some(PanelKind::Color);
                // Only one secondary bubble at a time.
                s.close_prop();
            }
            redraw(s);
        }
        BtnAction::WidthOpen => {
            let opening = s.panel_kind != Some(PanelKind::Width);
            s.close_panel();
            s.hover_btn = Some(idx);
            if opening {
                s.panel_kind = Some(PanelKind::Width);
                s.close_prop();
            }
            redraw(s);
        }
        BtnAction::Width(_) | BtnAction::Color(_) => {
            // Panel chips only exist in the popup panels.
        }
        BtnAction::Undo => {
            if s.store.undo() {
                redraw(s);
            }
        }
        BtnAction::Redo => {
            if s.store.redo() {
                redraw(s);
            }
        }
        BtnAction::Scroll => {
            if let Some(sel) = s.sel {
                s.close_panel();
                s.action = CloseAction::Scroll(sel);
                s.want_close = true;
            }
        }
        BtnAction::Ocr => {
            if let Some(sel) = s.sel {
                s.close_panel();
                s.action = CloseAction::Ocr(sel);
                s.want_close = true;
            }
        }
        BtnAction::Record => {
            if let Some(sel) = s.sel {
                s.close_panel();
                s.action = CloseAction::Record(sel, false);
                s.want_close = true;
            }
        }
        BtnAction::RecordGif => {
            if let Some(sel) = s.sel {
                s.close_panel();
                s.action = CloseAction::Record(sel, true);
                s.want_close = true;
            }
        }
        BtnAction::Pin => {
            if finish(s, true) {
                s.want_close = true;
            }
        }
        BtnAction::Finish => {
            if finish(s, false) {
                s.want_close = true;
            }
        }
        BtnAction::Cancel => {
            s.want_close = true;
        }
    }
}

/// Apply one property-bar chip to the active tool's remembered style.
fn click_prop(s: &mut Session, idx: usize) {
    let Some(btn) = s.prop_bar.as_ref().and_then(|pb| pb.buttons.get(idx)).cloned() else {
        return;
    };
    let (group, value) = (btn.group, btn.value);
    let ti = s.tool.index().min(s.styles.len() - 1);
    let style = &mut s.styles[ti];
    match s.tool {
        Tool::Rect => match group {
            0 => style.fill = value,
            1 => style.round = value == 1,
            _ => style.dashed = value == 1,
        },
        Tool::Ellipse => match group {
            0 => style.fill = value,
            _ => style.dashed = value == 1,
        },
        Tool::Line => style.dashed = value == 1,
        Tool::Arrow => match group {
            0 => style.arrow_head = value,
            _ => style.dashed = value == 1,
        },
        Tool::Pen => match group {
            0 => style.cap = value,
            _ => style.dashed = value == 1,
        },
        Tool::Highlight => style.opacity = value,
        Tool::Mosaic => style.strength = value,
        Tool::Number => style.number_size = value,
        Tool::Text => match group {
            0 => style.text_size = value,
            _ => style.bold = value == 1,
        },
        _ => {}
    }
    redraw(s);
}

fn click_panel(s: &mut Session, idx: usize) {
    let Some(btn) = s.panel.as_ref().and_then(|p| p.buttons.get(idx)).copied() else {
        return;
    };
    match btn.action {
        BtnAction::Width(i) => {
            s.stroke = STROKE_WIDTHS[i.min(STROKE_WIDTHS.len() - 1)];
            s.close_panel();
            crate::log(&format!("stroke width -> {}", s.stroke));
            redraw(s);
        }
        BtnAction::Color(i) => {
            s.color_idx = i.min(PALETTE.len() - 1);
            s.close_panel();
            redraw(s);
        }
        _ => {}
    }
}

fn key_down(vk: u16) -> bool {
    unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn on_key_down(s: &mut Session, vk: u32) {
    if s.edit.is_some() {
        return;
    }
    let vk = vk as u16;
    if vk == VK_ESCAPE {
        if s.panel_kind.is_some() {
            s.close_panel();
            redraw(s);
        } else if s.prop_open {
            s.close_prop();
            redraw(s);
        } else {
            s.want_close = true;
        }
    } else if vk == VK_RETURN {
        if finish(s, false) {
            s.want_close = true;
        }
    } else if vk == 0x5A {
        // Z / Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y
        if key_down(VK_CONTROL) {
            if key_down(VK_SHIFT) {
                if s.store.redo() {
                    redraw(s);
                }
            } else if s.store.undo() {
                redraw(s);
            }
        }
    } else if vk == 0x59 {
        if key_down(VK_CONTROL) && s.store.redo() {
            redraw(s);
        }
    } else if vk == 0x43 {
        // Ctrl+C
        if key_down(VK_CONTROL) && finish(s, false) {
            s.want_close = true;
        }
    }
}

// ---------------------------------------------------------------------------
// Window procedure
// ---------------------------------------------------------------------------

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut handled: Option<LRESULT> = None;
    let mut want_close = false;

    SESSION.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            // Re-entrant call while a borrow is alive (e.g. EN_KILLFOCUS during
            // DestroyWindow inside commit_edit): ignore it.
            return;
        };
        let Some(s) = borrow.as_mut() else {
            return;
        };
        match msg {
            WM_ERASEBKGND => handled = Some(1),
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = zeroed();
                BeginPaint(hwnd, &mut ps);
                // A paint cycle means the window content may have been lost:
                // repaint the whole client area instead of a dirty rect only.
                s.full_present = true;
                redraw(s);
                EndPaint(hwnd, &ps);
                handled = Some(0);
            }
            WM_TIMER => {
                if wparam == ANIM_TIMER_ID {
                    if tick_motion(s) {
                        redraw(s);
                    } else {
                        // Nothing is animating: stop the 16ms timer until the
                        // next event restarts it from `redraw`.
                        unsafe {
                            KillTimer(hwnd, ANIM_TIMER_ID);
                        }
                        s.anim_timer_on = false;
                    }
                }
                handled = Some(0);
            }
            WM_MOUSEMOVE => {
                let (x, y) = cursor_pos(lparam);
                on_mouse_move(s, x, y);
                handled = Some(0);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = cursor_pos(lparam);
                on_lbutton_down(s, x, y);
                handled = Some(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = cursor_pos(lparam);
                on_lbutton_up(s, x, y);
                handled = Some(0);
            }
            WM_RBUTTONUP => {
                if s.edit.is_none() {
                    if s.panel_kind.is_some() {
                        s.close_panel();
                        redraw(s);
                    } else if s.prop_open {
                        s.close_prop();
                        redraw(s);
                    } else {
                        s.want_close = true;
                    }
                }
                handled = Some(0);
            }
            WM_KEYDOWN => {
                on_key_down(s, wparam as u32);
                handled = Some(0);
            }
            WM_COMMAND => {
                let code = ((wparam >> 16) & 0xFFFF) as u32;
                let ctrl = lparam as HWND;
                if code == EN_KILLFOCUS {
                    if let Some(edit) = s.edit.as_ref() {
                        if edit.hwnd == ctrl {
                            commit_edit(s);
                        }
                    }
                }
                handled = Some(0);
            }
            WM_APP_TEXT_COMMIT => {
                if s.edit.is_some() {
                    commit_edit(s);
                }
                handled = Some(0);
            }
            WM_APP_TEXT_CANCEL => {
                if s.edit.is_some() {
                    cancel_edit(s);
                }
                handled = Some(0);
            }
            WM_SETCURSOR => {
                let hit = (lparam & 0xFFFF) as u32;
                if hit == HTCLIENT {
                    let over_control =
                        s.hover_btn.is_some() || s.hover_panel.is_some() || s.prop_inside;
                    let cursor = if over_control {
                        IDC_HAND
                    } else if s.stage == Stage::Select
                        || s.tool.is_drawing()
                        || s.tool == Tool::Eraser
                    {
                        IDC_MSG_CROSS
                    } else {
                        IDC_MSG_ARROW
                    };
                    SetCursor(LoadCursorW(null_mut(), cursor));
                    handled = Some(1);
                }
            }
            WM_CLOSE => {
                // Alt+F4 or an external close request cancels the capture.
                s.want_close = true;
                handled = Some(0);
            }
            WM_DESTROY => {
                unsafe {
                    KillTimer(hwnd, ANIM_TIMER_ID);
                }
                handled = Some(0);
            }
            _ => {}
        }
        want_close = s.want_close;
    });

    if let Some(r) = handled {
        if !want_close {
            return r;
        }
    }
    if want_close {
        // Detach the session BEFORE destroying the window so the re-entrant
        // WM_DESTROY / WM_NCDESTROY messages cannot trigger a second close.
        let session = SESSION.with(|c| c.borrow_mut().take());
        DestroyWindow(hwnd);
        if let Some(s) = session {
            for e in &s.errors {
                crate::log(&format!("error: {e}"));
            }
            let run = crate::run_opts();
            match s.action {
                CloseAction::Scroll(sel) => {
                    crate::log(&format!(
                        "overlay -> scroll {}x{} at ({},{})",
                        sel.w, sel.h, sel.x, sel.y
                    ));
                    crate::scroll::start(s.ox + sel.x, s.oy + sel.y, sel.w, sel.h);
                }
                CloseAction::Record(sel, gif) => {
                    crate::log(&format!(
                        "overlay -> record{} {}x{} at ({},{})",
                        if gif { " (gif)" } else { "" },
                        sel.w,
                        sel.h,
                        sel.x,
                        sel.y
                    ));
                    crate::record::start(
                        IRect::new(s.ox + sel.x, s.oy + sel.y, sel.w, sel.h),
                        if gif {
                            Some(crate::record::RecordFormat::Gif)
                        } else {
                            None
                        },
                    );
                }
                CloseAction::Ocr(sel) => {
                    let ir = tiny_skia::IntRect::from_ltrb(sel.x, sel.y, sel.right(), sel.bottom());
                    match ir.and_then(|r| s.base.clone_rect(r)) {
                        Some(crop) => {
                            crate::log(&format!("overlay -> ocr {}x{}", sel.w, sel.h));
                            crate::ocr::handle_selection(crop, s.ox + sel.x, s.oy + sel.y);
                        }
                        None => {
                            crate::log("overlay -> ocr: crop failed");
                            crate::cli_finished(crate::cli::EXIT_FAILED);
                        }
                    }
                }
                action => {
                    if !s.errors.is_empty() && !run.cli {
                        let msg = s.errors.join("\n");
                        let title = wide("RustShot");
                        let text = wide(&msg);
                        MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING);
                    }
                    let code = if !s.errors.is_empty() {
                        crate::cli::EXIT_FAILED
                    } else if action == CloseAction::Finish {
                        crate::cli::EXIT_OK
                    } else {
                        crate::cli::EXIT_CANCELLED
                    };
                    crate::log(&format!(
                        "overlay closed action={} errors={} code={}",
                        if action == CloseAction::Finish { "finish" } else { "cancel" },
                        s.errors.len(),
                        code
                    ));
                    crate::cli_finished(code);
                }
            }
        } else {
            crate::log("overlay closed");
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
