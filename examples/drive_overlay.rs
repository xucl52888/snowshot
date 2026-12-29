//! Manual end-to-end driver for a running RustShot overlay (no physical mouse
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
//!   width:<0..3>                                     open width panel and pick a width
//!   color:<0..5>                                     pick a palette colour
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

use std::ptr::null;
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const MK_LBUTTON: usize = 0x0001;

// Must match render.rs toolbar geometry.
const TB_BTN: i32 = 36;
const TB_PAD: i32 = 8;
const TB_H: i32 = 48;
const TB_GAP: i32 = 15;
const N_TOOLS: i32 = 11;
const N_COLORS: i32 = 6;
const PILL_W: i32 = N_TOOLS * TB_BTN + TB_GAP + TB_BTN + TB_GAP + 3 * TB_BTN
    + TB_GAP
    + 7 * TB_BTN
    + TB_PAD * 2;
const PANEL_W: i32 = 4 * 42 + 12;
const PANEL_H: i32 = 44;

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
}

impl Layout {
    /// Toolbar button index → centre. Order: tools(0..10), colour(11), width(12), undo(13), redo(14),
    /// scroll(15), ocr(16), record(17), record_gif(18), pin(19), finish(20), cancel(21).
    fn slot(&self, slot: i32) -> (i32, i32) {
        let mut x = self.pill_x + TB_PAD;
        if slot < N_TOOLS {
            return (x + slot * TB_BTN + TB_BTN / 2, self.pill_y + TB_H / 2);
        }
        x += N_TOOLS * TB_BTN + TB_GAP;
        if slot == N_TOOLS {
            return (x + TB_BTN / 2, self.pill_y + TB_H / 2);
        }
        x += TB_BTN + TB_GAP;
        let after = slot - N_TOOLS - 1; // 0 width, 1 undo, 2 redo, then gap, 3 scroll ... 9 cancel
        if after < 3 {
            return (x + after * TB_BTN + TB_BTN / 2, self.pill_y + TB_H / 2);
        }
        x += 3 * TB_BTN + TB_GAP;
        (x + (after - 3) * TB_BTN + TB_BTN / 2, self.pill_y + TB_H / 2)
    }

    fn panel_slot(&self, i: i32) -> (i32, i32) {
        let w = PANEL_W;
        let mut y = self.pill_y - 8 - PANEL_H;
        if y < 6 {
            y = self.pill_y + TB_H + 8;
        }
        let mut x = self.pill_x + PILL_W - w - 4;
        if x < 6 {
            x = 6;
        }
        (x + 6 + i * 42 + 20, y + PANEL_H / 2)
    }

    /// Palette popup is centred above the colour button.
    fn color_panel_slot(&self, i: i32) -> (i32, i32) {
        let w = N_COLORS * 42 + 12;
        let mut y = self.pill_y - 8 - PANEL_H;
        if y < 6 {
            y = self.pill_y + TB_H + 8;
        }
        let (cx, _) = self.slot(N_TOOLS);
        let mut x = cx - w / 2;
        if x < 6 {
            x = 6;
        }
        if x + w > 1914 {
            x = 1914 - w;
        }
        (x + 6 + i * 42 + 20, y + PANEL_H / 2)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut sel = (300, 300, 900, 700);
    let mut cmds: Vec<String> = Vec::new();
    let mut k = 0;
    while k < args.len() {
        if args[k] == "--sel" {
            let (a, b, c, d) = parse_quad(&args[k + 1]);
            sel = (a, b, c, d);
            k += 2;
        } else {
            cmds.push(args[k].clone());
            k += 1;
        }
    }

    let cls = wide("RustShotOverlay");
    unsafe {
        let h = FindWindowW(cls.as_ptr(), null());
        if h.is_null() {
            eprintln!("overlay window not found");
            std::process::exit(1);
        }
        let (x0, y0, x1, y1) = sel;
        drag(h, x0, y0, x1, y1);
        println!("selection ({x0},{y0})->({x1},{y1})");

        let mut pill_x = (x0 + x1) / 2 - PILL_W / 2;
        let mut pill_y = y1 + 12;
        if pill_y + TB_H > 1080 {
            pill_y = y0 - 12 - TB_H;
        }
        if pill_x + PILL_W > 1914 {
            pill_x = 1914 - PILL_W;
        }
        if pill_x < 6 {
            pill_x = 6;
        }
        if pill_y < 6 {
            pill_y = 6;
        }
        let lay = Layout { pill_x, pill_y };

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
                    let ax = x0 + 60;
                    let ay = y0 + 60;
                    drag(h, ax, ay, ax + 160, ay + 90);
                    println!("{name} drawn");
                }
                "tool" => {
                    let idx: i32 = arg.unwrap().parse().unwrap();
                    let (bx, by) = lay.slot(idx);
                    click(h, bx, by);
                }
                "color" => {
                    let idx: i32 = arg.unwrap().parse().unwrap();
                    let (bx, by) = lay.slot(N_TOOLS);
                    click(h, bx, by); // open the palette panel
                    let (px, py) = lay.color_panel_slot(idx);
                    click(h, px, py);
                    println!("color {idx} chosen");
                }
                "width" => {
                    let idx: i32 = arg.unwrap().parse().unwrap();
                    let (wx, wy) = lay.slot(N_TOOLS + 1);
                    click(h, wx, wy); // open the width panel
                    let (px, py) = lay.panel_slot(idx);
                    click(h, px, py);
                    println!("width {idx} chosen");
                }
                "undo" | "redo" => {
                    let slot = if name == "undo" { 13 } else { 14 };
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
                "drag" => {
                    let (a, b, c, d) = parse_quad(arg.unwrap());
                    drag(h, a, b, c, d);
                }
                "number" => {
                    let (x, y) = parse_pair(arg.unwrap());
                    let (bx, by) = lay.slot(9);
                    click(h, bx, by);
                    click(h, x, y);
                    println!("number placed at ({x},{y})");
                }
                "erase" => {
                    let (a, b, c, d) = parse_quad(arg.unwrap());
                    let (bx, by) = lay.slot(10);
                    click(h, bx, by);
                    // small helper: drag in steps so every intermediate mouse move erases
                    drag(h, a, b, c, d);
                    println!("erased along ({a},{b})->({c},{d})");
                }
                "text" => {
                    let (bx, by) = lay.slot(8);
                    click(h, bx, by);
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
                        let content = wide(arg.unwrap_or("你好 RustShot 文字工具"));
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
                    let cx = (x0 + x1) / 2;
                    let cy = (y0 + y1) / 2;
                    drag(h, cx, cy, cx + dx, cy + dy);
                    println!("selection moved by ({dx},{dy})");
                }
                "resize" => {
                    let (dx, dy) = parse_pair(arg.unwrap());
                    let (bx, by) = lay.slot(0);
                    click(h, bx, by);
                    drag(h, x1, y1, x1 + dx, y1 + dy);
                    println!("selection resized SE by ({dx},{dy})");
                }
                "scroll" => {
                    let (bx, by) = lay.slot(15);
                    click(h, bx, by);
                    println!("scroll clicked");
                }
                "ocr" => {
                    let (bx, by) = lay.slot(16);
                    click(h, bx, by);
                    println!("ocr clicked");
                }
                "record" => {
                    let (bx, by) = lay.slot(17);
                    click(h, bx, by);
                    println!("record clicked");
                }
                "gif" => {
                    let (bx, by) = lay.slot(18);
                    click(h, bx, by);
                    println!("gif clicked");
                }
                "pin" => {
                    let (bx, by) = lay.slot(19);
                    click(h, bx, by);
                    println!("pin clicked");
                }
                "finish" => {
                    let (bx, by) = lay.slot(20);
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
                    let cls = wide("RustShotScrollTarget");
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
                    let cls = wide("RustShotRecordBar");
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
                    let cls = wide("RustShotScrollBar");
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
