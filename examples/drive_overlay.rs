//! Manual end-to-end driver: posts a box selection + Enter to a running
//! RustShot overlay (no physical mouse needed). Run with:
//!   cargo run --example drive_overlay
//! Optional args: `rect` (draw a rectangle with the toolbar first) and/or
//! `text` (type into the inline text box).

use std::ptr::null;
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const MK_LBUTTON: usize = 0x0001;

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
    sleep(Duration::from_millis(200));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cls = wide("RustShotOverlay");
    unsafe {
        let h = FindWindowW(cls.as_ptr(), null());
        if h.is_null() {
            eprintln!("overlay window not found");
            std::process::exit(1);
        }
        // Selection: (300,300) -> (900,700)
        drag(h, 300, 300, 900, 700);
        println!("selection sent");

        if args.iter().any(|a| a == "rect") {
            // Toolbar sits under the selection (bottom = 700); second tool button is Rect.
            let cx = (300 + 900) / 2;
            let tb_x = cx - 603 / 2;
            let tb_y = 700 + 10;
            let rect_btn_x = tb_x + 6 + 36 + 18;
            let btn_y = tb_y + 22;
            click(h, rect_btn_x, btn_y);
            println!("rect tool clicked at ({rect_btn_x},{btn_y})");
            drag(h, 420, 380, 620, 500);
            println!("rectangle drawn");
        }

        if args.iter().any(|a| a == "text") {
            // 7th tool button = Text; click inside selection, then fill the EDIT child.
            let cx = (300 + 900) / 2;
            let tb_x = cx - 603 / 2;
            let tb_y = 700 + 10;
            let text_btn_x = tb_x + 6 + 36 * 6 + 18;
            click(h, text_btn_x, tb_y + 22);
            click(h, 450, 600);
            sleep(Duration::from_millis(200));
            let edit_cls = wide("EDIT");
            let edit = FindWindowExW(h, std::ptr::null_mut(), edit_cls.as_ptr(), std::ptr::null());
            println!("edit child: {edit:?}");
            if !edit.is_null() {
                let content = wide("你好 RustShot 文字工具");
                SendMessageW(edit, WM_SETTEXT, 0, content.as_ptr() as isize);
                sleep(Duration::from_millis(100));
                PostMessageW(edit, WM_KEYDOWN, 0x0D, 0); // VK_RETURN commits
                sleep(Duration::from_millis(300));
                println!("text committed");
            }
        }

        press(h, 0x0D); // VK_RETURN
        sleep(Duration::from_millis(900));
        let h2 = FindWindowW(cls.as_ptr(), null());
        println!(
            "overlay after enter: {}",
            if h2.is_null() { "closed" } else { "still open" }
        );
    }
}
