//! Debug helper: crop a PNG.  cargo run --example png_crop -- in.png out.png x y w h

use tiny_skia::{IntRect, Pixmap};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 6 {
        eprintln!("usage: png_crop in.png out.png x y w h");
        std::process::exit(1);
    }
    let pix = Pixmap::load_png(&a[0]).expect("load png");
    let x: i32 = a[2].parse().unwrap();
    let y: i32 = a[3].parse().unwrap();
    let w: u32 = a[4].parse().unwrap();
    let h: u32 = a[5].parse().unwrap();
    let rect = IntRect::from_xywh(x, y, w, h).expect("valid rect");
    let out = pix.clone_rect(rect).expect("crop");
    out.save_png(&a[1]).expect("save png");
    println!("cropped {}x{} -> {}", out.width(), out.height(), a[1]);
}
