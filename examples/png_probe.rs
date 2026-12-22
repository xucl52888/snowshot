//! Debug helper: print the RGB colour of pixels in a PNG.
//!   cargo run --example png_probe -- img.png x,y x,y ...

use tiny_skia::Pixmap;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("usage: png_probe img.png x,y [x,y ...]");
        std::process::exit(1);
    }
    let pix = Pixmap::load_png(&a[0]).expect("load png");
    println!("size {}x{}", pix.width(), pix.height());
    for s in &a[1..] {
        let mut it = s.split(',');
        let x: u32 = it.next().unwrap().parse().unwrap();
        let y: u32 = it.next().unwrap().parse().unwrap();
        match pix.pixel(x, y) {
            Some(p) => println!("{x},{y} {} {} {} {}", p.red(), p.green(), p.blue(), p.alpha()),
            None => println!("{x},{y} out-of-bounds"),
        }
    }
}
