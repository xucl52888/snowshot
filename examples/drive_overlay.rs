//! Manual end-to-end driver for a running SnowShot overlay (no physical mouse
//! needed): posts mouse/keyboard messages straight to the overlay window.
//!
//!   cargo run --example drive_overlay -- [--sel x0,y0,x1,y1] <cmd>...
//!
//! Commands (executed in order):
//!   rect | line | arrow | pen | highlight | mosaic   pick tool, drag a sample shape
//!   tool:<0..10>                                     click a toolbar tool button
//!   click:x,y                                        left click inside the overlay
//!   move:x,y                                         hover mouse over a point
//!   drag:x0,y0,x1,y1                                 left drag
//!   number:x,y                                        place a step number
//!   erase:x0,y0,x1,y1                                eraser drag
//!   width:<0..2>                                     click a stroke-width dot on the style bar
//!   color:<0..5>                                     click a palette swatch on the style bar
//!   undo | redo                                      toolbar undo / redo
//!   text:CONTENT                                     text tool + type + Enter
//!   movesel:dx,dy                                    Select tool, drag selection by delta
//!   resize:dx,dy                                     Select tool, drag SE handle by delta
//!   scroll | ocr | record | gif                      click toolbar scroll / OCR / record / GIF button
//!   pin                                              click toolbar pin button (finishes)
//!   finish                                           click green ✓ (finishes)
//!   enter | esc                                      keyboard finish / cancel
//!   wait:ms                                          sleep
//!   vscroll:<n>[,ms]                                 post n WM_VSCROLL line-downs (260 ms apart by default)
//!   scroll_auto                                      click the auto-scroll (▶/⏸) button on the scroll bar
//!   scroll_done | scroll_cancel                      click ✓ / ✕ on the scrolling capture bar
//!   record_done | record_cancel | record_pause       click ✓ / ✕ / ⏸ on the recording bar

use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, MapVirtualKeyW, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
};

/// Extra `keybd_event` flags: arrow keys / Insert..Delete are extended keys.
fn key_ext(vk: u8) -> u32 {
    match vk {
        0x21..=0x28 | 0x2D | 0x2E | 0x90 | 0x91 | 0xA3 | 0xA5 => KEYEVENTF_EXTENDEDKEY,
        _ => 0,
    }
}
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const MK_LBUTTON: usize = 0x0001;

// Must match render.rs toolbar / style bar geometry.
const TB_BTN: i32 = 36;
const TB_PAD: i32 = 8;
const TB_H: i32 = 48;
const TB_GAP: i32 = 14;
const N_TOOLS: i32 = 11;
const N_WIDTHS: i32 = 3;
const PILL_W: i32 = N_TOOLS * TB_BTN + TB_GAP + 4 * TB_BTN + TB_GAP + 5 * TB_BTN + TB_PAD * 2;
const STYLE_H: i32 = 40;
const STYLE_PAD: i32 = 10;
const STYLE_W_SLOT: i32 = 28;
const STYLE_C_SLOT: i32 = 30;
const STYLE_DIV_GAP: i32 = 8;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn lp(x: i32, y: i32) -> LPARAM {
    (((y as isize) << 16) | ((x as isize) & 0xFFFF)) as LPARAM
}

unsafe fn click(hwnd: HWND, x: i32, y: i32) {
    PostMessageW(hwnd, WM_LBUTTONDOWN, 0, lp(x, y));
    sleep(Duration::from_millis(60));
    PostMessageW(hwnd, WM_LBUTTONUP, 0, lp(x, y));
    sleep(Duration::from_millis(120));
}

unsafe fn drag(hwnd: HWND, x0: i32, y0: i32, x1: i32, y1: i32) {
    PostMessageW(hwnd, WM_LBUTTONDOWN, MK_LBUTTON, lp(x0, y0));
    sleep(Duration::from_millis(80));
    let steps = 8;
    for i in 1..=steps {
        let x = x0 + (x1 - x0) * i / steps;
        let y = y0 + (y1 - y0) * i / steps;
        PostMessageW(hwnd, WM_MOUSEMOVE, MK_LBUTTON, lp(x, y));
        sleep(Duration::from_millis(25));
    }
    PostMessageW(hwnd, WM_LBUTTONUP, 0, lp(x1, y1));
    sleep(Duration::from_millis(250));
}

unsafe fn press(hwnd: HWND, vk: u16) {
    PostMessageW(hwnd, WM_KEYDOWN, vk as usize, 0);
    sleep(Duration::from_millis(220));
}

fn parse_pair(s: &str) -> (i32, i32) {
    let mut it = s.split(',');
    let a = it.next().and_then(|v| v.parse().ok()).expect("pair x,y");
    let b = it.next().and_then(|v| v.parse().ok()).expect("pair x,y");
    (a, b)
}

fn parse_quad(s: &str) -> (i32, i32, i32, i32) {
    let v: Vec<i32> = s
        .split(',')
        .map(|p| p.parse().expect("quad x0,y0,x1,y1"))
        .collect();
    assert_eq!(v.len(), 4, "quad needs 4 numbers");
    (v[0], v[1], v[2], v[3])
}

struct Layout {
    pill_x: i32,
    pill_y: i32,
    /// UI scale (same as the overlay's: `SNOWSHOT_UI_SCALE` env override).
    scale: f32,
    /// Currently selected tool index (0 = Select .. 10 = Eraser), tracked from
    /// the commands so style-bar slots match what the bar actually shows.
    tool: i32,
}

/// Mirrors `render::style_spec`: which style-bar sections a tool shows.
fn style_has_widths(tool: i32) -> bool {
    matches!(tool, 1..=6) // rect, ellipse, line, arrow, pen, highlight
}

fn style_has_colors(tool: i32) -> bool {
    matches!(tool, 1..=6 | 8 | 9) // + text, number
}

impl Layout {
    /// Toolbar button index → centre. Order: tools(0..10), scroll(11), ocr(12),
    /// record(13), gif(14), undo(15), redo(16), pin(17), cancel(18), finish(19).
    fn scaled(&self, logical: i32) -> i32 {
        (logical as f32 * self.scale).round() as i32
    }

    fn slot(&self, slot: i32) -> (i32, i32) {
        let cy = self.pill_y + self.scaled(TB_H) / 2;
        let mut x = self.pill_x + self.scaled(TB_PAD);
        if slot < N_TOOLS {
            return (x + self.scaled(slot * TB_BTN + TB_BTN / 2), cy);
        }
        x += self.scaled(N_TOOLS * TB_BTN + TB_GAP);
        let after = slot - N_TOOLS; // 0..3 utilities, then gap, 4..8 actions
        if after < 4 {
            return (x + self.scaled(after * TB_BTN + TB_BTN / 2), cy);
        }
        x += self.scaled(4 * TB_BTN + TB_GAP);
        (x + self.scaled((after - 4) * TB_BTN + TB_BTN / 2), cy)
    }

    /// Style bar sits 8px under the toolbar, left-aligned with it.
    fn style_y(&self) -> i32 {
        self.pill_y + self.scaled(TB_H + 8 + STYLE_H / 2)
    }

    fn width_slot(&self, i: i32) -> (i32, i32) {
        if !style_has_widths(self.tool) {
            println!("note: tool {} shows no width dots", self.tool);
        }
        (
            self.pill_x + self.scaled(STYLE_PAD + i * STYLE_W_SLOT + STYLE_W_SLOT / 2),
            self.style_y(),
        )
    }

    fn color_slot(&self, i: i32) -> (i32, i32) {
        if !style_has_colors(self.tool) {
            println!("note: tool {} shows no style bar", self.tool);
        }
        // Width dots and their divider only take space when the bar shows them.
        let width_part = if style_has_widths(self.tool) {
            N_WIDTHS * STYLE_W_SLOT + STYLE_DIV_GAP * 2 + 1
        } else {
            0
        };
        let x0 = self.pill_x + self.scaled(STYLE_PAD + width_part);
        (
            x0 + self.scaled(i * STYLE_C_SLOT + STYLE_C_SLOT / 2),
            self.style_y(),
        )
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut sel = (300, 300, 900, 700);
    let mut skip_drag = false;
    let mut cmds: Vec<String> = Vec::new();
    let mut k = 0;
    while k < args.len() {
        if args[k] == "--sel" {
            let (a, b, c, d) = parse_quad(&args[k + 1]);
            sel = (a, b, c, d);
            k += 2;
        } else if args[k] == "--nodrag" {
            // Keep the overlay in Stage::Select (no initial selection drag), for
            // testing the window pre-selection highlight / click-to-pick.
            skip_drag = true;
            k += 1;
        } else {
            cmds.push(args[k].clone());
            k += 1;
        }
    }

    let cls = wide("SnowShotOverlay");
    unsafe {
        let h = FindWindowW(cls.as_ptr(), null());
        if h.is_null() {
            eprintln!("overlay window not found");
            std::process::exit(1);
        }
        // Make sure the overlay owns the foreground so real key events
        // (keybd_event in press/hold/combo) reach it.
        SetForegroundWindow(h);
        sleep(Duration::from_millis(150));

        let (x0, y0, x1, y1) = sel;
        if skip_drag {
            println!("nodrag: staying in select stage");
        } else {
            drag(h, x0, y0, x1, y1);
            println!("selection ({x0},{y0})->({x1},{y1})");
        }

        // Toolbar is right-aligned with the selection, clamped to the screen.
        // Geometry scales by the overlay UI scale (`SNOWSHOT_UI_SCALE`).
        let scale = std::env::var("SNOWSHOT_UI_SCALE")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|f| f.is_finite() && (0.75..=4.0).contains(f))
            .unwrap_or(1.0);
        let sc = |v: i32| (v as f32 * scale).round() as i32;
        let sw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let sh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let pill_w = sc(PILL_W);
        let mut pill_x = x1 - pill_w;
        if pill_x + pill_w > sw - sc(6) {
            pill_x = sw - sc(6) - pill_w;
        }
        if pill_x < sc(6) {
            pill_x = sc(6);
        }
        let mut pill_y = y1 + sc(12);
        if pill_y + sc(TB_H) > sh - sc(6) {
            pill_y = y0 - sc(12) - sc(TB_H);
        }
        if pill_y < sc(6) {
            pill_y = sc(6);
        }
        let mut lay = Layout {
            pill_x,
            pill_y,
            scale,
            tool: 0,
        };

        for cmd in &cmds {
            let (name, arg) = match cmd.split_once(':') {
                Some((n, a)) => (n, Some(a)),
                None => (cmd.as_str(), None),
            };
            match name {
                // ---- shape tools with a sample drag ----
                "rect" | "ellipse" | "arrow" | "pen" | "mosaic" | "line" | "highlight" => {
                    let tool_idx = match name {
                        "rect" => 1,
                        "ellipse" => 2,
                        "line" => 3,
                        "arrow" => 4,
                        "pen" => 5,
                        "highlight" => 6,
                        "mosaic" => 7,
                        _ => unreachable!(),
                    };
                    let (bx, by) = lay.slot(tool_idx);
                    click(h, bx, by);
                    lay.tool = tool_idx;
                    let ax = x0 + 60;
                    let ay = y0 + 60;
                    drag(h, ax, ay, ax + 160, ay + 90);
                    println!("{name} drawn");
                }
                "tool" => {
                    let idx: i32 = arg.unwrap().parse().unwrap();
                    let (bx, by) = lay.slot(idx);
                    click(h, bx, by);
                    lay.tool = idx;
                    println!("tool {idx} chosen");
                }
                "color" => {
                    let idx: i32 = arg.unwrap().parse().unwrap();
                    let (cx, cy) = lay.color_slot(idx);
                    click(h, cx, cy);
                    println!("color {idx} chosen");
                }
                "width" => {
                    let idx: i32 = arg.unwrap().parse().unwrap();
                    let (wx, wy) = lay.width_slot(idx);
                    click(h, wx, wy);
                    println!("width {idx} chosen");
                }
                "undo" | "redo" => {
                    let slot = if name == "undo" { 15 } else { 16 };
                    let (bx, by) = lay.slot(slot);
                    click(h, bx, by);
                }
                "click" => {
                    let (x, y) = parse_pair(arg.unwrap());
                    click(h, x, y);
                }
                "move" => {
                    let (x, y) = parse_pair(arg.unwrap());
                    PostMessageW(h, WM_MOUSEMOVE, 0, lp(x, y));
                    sleep(Duration::from_millis(60));
                }
                "syskey" => {
                    // Post WM_SYSKEYDOWN directly (Alt-held keys such as Alt+C).
                    let vk: u16 = arg.unwrap().parse().unwrap();
                    PostMessageW(h, WM_SYSKEYDOWN, vk as usize, 0);
                    sleep(Duration::from_millis(160));
                    println!("syskey {vk}");
                }
                "wheel" => {
                    // wheel:x,y,delta  (delta in multiples of 120, e.g. 120 / -120)
                    let v: Vec<i32> = arg
                        .unwrap()
                        .split(',')
                        .map(|p| p.parse().expect("wheel x,y,delta"))
                        .collect();
                    assert_eq!(v.len(), 3, "wheel needs x,y,delta");
                    let wparam = ((v[2] as i16 as u16) as usize) << 16;
                    PostMessageW(h, WM_MOUSEWHEEL, wparam, lp(v[0], v[1]));
                    sleep(Duration::from_millis(120));
                }
                "press" | "hold" | "release" => {
                    // Real key events (keybd_event) so modifier state like
                    // Shift / Alt / Ctrl is visible to GetKeyState.
                    let vk: u8 = arg.unwrap().parse().unwrap();
                    let scan = MapVirtualKeyW(vk as u32, 0) as u8;
                    let ext = key_ext(vk);
                    match name {
                        "press" => {
                            keybd_event(vk, scan, ext, 0);
                            sleep(Duration::from_millis(60));
                            keybd_event(vk, scan, ext | KEYEVENTF_KEYUP, 0);
                            sleep(Duration::from_millis(120));
                        }
                        "hold" => {
                            keybd_event(vk, scan, ext, 0);
                            sleep(Duration::from_millis(80));
                        }
                        _ => {
                            keybd_event(vk, scan, ext | KEYEVENTF_KEYUP, 0);
                            sleep(Duration::from_millis(80));
                        }
                    }
                    println!("{name} vk {vk}");
                }
                "combo" => {
                    // combo:mod,vk — hold mod, press vk, release mod.
                    let parts: Vec<u8> = arg
                        .unwrap()
                        .split(',')
                        .map(|p| p.parse().expect("combo mod,vk"))
                        .collect();
                    assert_eq!(parts.len(), 2, "combo needs mod,vk");
                    let scan = |k: u8| MapVirtualKeyW(k as u32, 0) as u8;
                    keybd_event(parts[0], scan(parts[0]), key_ext(parts[0]), 0);
                    sleep(Duration::from_millis(60));
                    keybd_event(parts[1], scan(parts[1]), key_ext(parts[1]), 0);
                    sleep(Duration::from_millis(60));
                    keybd_event(
                        parts[1],
                        scan(parts[1]),
                        key_ext(parts[1]) | KEYEVENTF_KEYUP,
                        0,
                    );
                    sleep(Duration::from_millis(60));
                    keybd_event(
                        parts[0],
                        scan(parts[0]),
                        key_ext(parts[0]) | KEYEVENTF_KEYUP,
                        0,
                    );
                    sleep(Duration::from_millis(150));
                    println!("combo {:?}", parts);
                }
                "cursor" => {
                    // Ask the overlay to re-run its WM_SETCURSOR handler for
                    // HTCLIENT, then read the cursor shared with its input queue.
                    let tid = GetWindowThreadProcessId(h, null_mut());
                    let me = GetCurrentThreadId();
                    AttachThreadInput(me, tid, 1);
                    PostMessageW(h, WM_SETCURSOR, h as usize, 1);
                    sleep(Duration::from_millis(150));
                    let cur = GetCursor();
                    AttachThreadInput(me, tid, 0);
                    let cross = LoadCursorW(null_mut(), IDC_CROSS);
                    let arrow = LoadCursorW(null_mut(), IDC_ARROW);
                    let hand = LoadCursorW(null_mut(), IDC_HAND);
                    let kind = if cur.is_null() {
                        "none"
                    } else if cur == cross {
                        "cross"
                    } else if cur == arrow {
                        "arrow"
                    } else if cur == hand {
                        "hand"
                    } else {
                        "custom"
                    };
                    println!("cursor {kind}");
                }
                "drag" => {
                    let (a, b, c, d) = parse_quad(arg.unwrap());
                    drag(h, a, b, c, d);
                }
                "number" => {
                    let (x, y) = parse_pair(arg.unwrap());
                    let (bx, by) = lay.slot(9);
                    click(h, bx, by);
                    lay.tool = 9;
                    click(h, x, y);
                    println!("number placed at ({x},{y})");
                }
                "erase" => {
                    let (a, b, c, d) = parse_quad(arg.unwrap());
                    let (bx, by) = lay.slot(10);
                    click(h, bx, by);
                    lay.tool = 10;
                    // small helper: drag in steps so every intermediate mouse move erases
                    drag(h, a, b, c, d);
                    println!("erased along ({a},{b})->({c},{d})");
                }
                "text" => {
                    let (bx, by) = lay.slot(8);
                    click(h, bx, by);
                    lay.tool = 8;
                    click(h, x0 + 150, y1 - 80);
                    sleep(Duration::from_millis(200));
                    let edit_cls = wide("EDIT");
                    let edit = FindWindowExW(
                        h,
                        std::ptr::null_mut(),
                        edit_cls.as_ptr(),
                        std::ptr::null(),
                    );
                    if edit.is_null() {
                        println!("edit child not found");
                    } else {
                        let content = wide(arg.unwrap_or("你好 SnowShot 文字工具"));
                        SendMessageW(edit, WM_SETTEXT, 0, content.as_ptr() as isize);
                        sleep(Duration::from_millis(100));
                        PostMessageW(edit, WM_KEYDOWN, 0x0D, 0);
                        sleep(Duration::from_millis(300));
                        println!("text committed");
                    }
                }
                "movesel" => {
                    let (dx, dy) = parse_pair(arg.unwrap());
                    let (bx, by) = lay.slot(0);
                    click(h, bx, by);
                    lay.tool = 0;
                    let cx = (x0 + x1) / 2;
                    let cy = (y0 + y1) / 2;
                    drag(h, cx, cy, cx + dx, cy + dy);
                    println!("selection moved by ({dx},{dy})");
                }
                "resize" => {
                    let (dx, dy) = parse_pair(arg.unwrap());
                    let (bx, by) = lay.slot(0);
                    click(h, bx, by);
                    lay.tool = 0;
                    drag(h, x1, y1, x1 + dx, y1 + dy);
                    println!("selection resized SE by ({dx},{dy})");
                }
                "scroll" => {
                    let (bx, by) = lay.slot(11);
                    click(h, bx, by);
                    println!("scroll clicked");
                }
                "ocr" => {
                    let (bx, by) = lay.slot(12);
                    click(h, bx, by);
                    println!("ocr clicked");
                }
                "record" => {
                    let (bx, by) = lay.slot(13);
                    click(h, bx, by);
                    println!("record clicked");
                }
                "gif" => {
                    let (bx, by) = lay.slot(14);
                    click(h, bx, by);
                    println!("gif clicked");
                }
                "pin" => {
                    let (bx, by) = lay.slot(17);
                    click(h, bx, by);
                    println!("pin clicked");
                }
                "finish" => {
                    let (bx, by) = lay.slot(19);
                    click(h, bx, by);
                    println!("finish clicked");
                }
                "vscroll" => {
                    // vscroll:<n> posts one line-down every 260 ms (the default
                    // leisurely pace); vscroll:<n>,<ms> overrides the interval.
                    let raw = arg.unwrap();
                    let (n, ms) = match raw.split_once(',') {
                        Some((a, b)) => (a.parse::<i32>().unwrap(), b.parse::<u64>().unwrap()),
                        None => (raw.parse::<i32>().unwrap(), 260),
                    };
                    let cls = wide("SnowShotScrollTarget");
                    let target = FindWindowW(cls.as_ptr(), null());
                    if target.is_null() {
                        println!("scroll target window not found");
                    } else {
                        let code = if n >= 0 { 1 /* SB_LINEDOWN */ } else { 0 /* SB_LINEUP */ };
                        for _ in 0..n.abs() {
                            PostMessageW(target, WM_VSCROLL, code, 0);
                            sleep(Duration::from_millis(ms));
                        }
                        println!("vscroll x{n} every {ms}ms posted");
                    }
                }
                "record_done" | "record_cancel" | "record_pause" => {
                    let cls = wide("SnowShotRecordBar");
                    let bar = FindWindowW(cls.as_ptr(), null());
                    if bar.is_null() {
                        println!("record bar window not found");
                    } else {
                        // BAR_W = 480, BAR_H = 44: pause (376,22), finish (416,22), cancel (456,22)
                        let x = match name {
                            "record_done" => 416,
                            "record_cancel" => 456,
                            _ => 376,
                        };
                        click(bar, x, 22);
                        println!("{name} clicked");
                    }
                }
                "scroll_done" | "scroll_cancel" | "scroll_auto" => {
                    let cls = wide("SnowShotScrollBar");
                    let bar = FindWindowW(cls.as_ptr(), null());
                    if bar.is_null() {
                        println!("scroll bar window not found");
                    } else {
                        // BAR_W = 452, BAR_H = 44: auto (348,22), finish (388,22), cancel (428,22)
                        let x = match name {
                            "scroll_done" => 388,
                            "scroll_cancel" => 428,
                            _ => 348,
                        };
                        click(bar, x, 22);
                        println!("{name} clicked");
                    }
                }
                "enter" => press(h, 0x0D),
                "esc" => press(h, 0x1B),
                "wait" => sleep(Duration::from_millis(arg.unwrap().parse().unwrap())),
                other => {
                    eprintln!("unknown command: {other}");
                    std::process::exit(2);
                }
            }
        }
        sleep(Duration::from_millis(800));
        let h2 = FindWindowW(cls.as_ptr(), null());
        println!(
            "overlay after commands: {}",
            if h2.is_null() { "closed" } else { "still open" }
        );
    }
}
