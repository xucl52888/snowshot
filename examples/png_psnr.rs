//! Compare two same-sized PNGs: prints PSNR (RGB) and mean absolute error.
//! Usage: png_psnr <reference.png> <test.png>

use tiny_skia::Pixmap;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 2 {
        eprintln!("usage: png_psnr <reference.png> <test.png>");
        std::process::exit(1);
    }
    let load = |p: &str| {
        let data = std::fs::read(p).expect("read png");
        Pixmap::decode_png(&data).expect("decode png")
    };
    let (refp, testp) = (load(&a[0]), load(&a[1]));
    if refp.width() != testp.width() || refp.height() != testp.height() {
        eprintln!(
            "size mismatch: {}x{} vs {}x{}",
            refp.width(),
            refp.height(),
            testp.width(),
            testp.height()
        );
        std::process::exit(2);
    }
    let sharp = |p: &Pixmap| -> f64 {
        let (w, h) = (p.width() as i32, p.height() as i32);
        let d = p.data();
        let l = |x: i32, y: i32| -> f64 {
            let i = ((y * w + x) * 4) as usize;
            0.299 * d[i] as f64 + 0.587 * d[i + 1] as f64 + 0.114 * d[i + 2] as f64
        };
        let (mut sum, mut cnt) = (0.0f64, 0usize);
        for y in 0..h {
            for x in 0..w {
                if x + 1 < w {
                    sum += (l(x + 1, y) - l(x, y)).abs();
                    cnt += 1;
                }
                if y + 1 < h {
                    sum += (l(x, y + 1) - l(x, y)).abs();
                    cnt += 1;
                }
            }
        }
        sum / cnt as f64
    };
    println!("sharpness: ref={:.2} test={:.2}", sharp(&refp), sharp(&testp));
    let n = (refp.width() * refp.height()) as f64;
    let (r, t) = (refp.data(), testp.data());
    let mut mse_acc = 0.0f64;
    let mut abs_acc = 0.0f64;
    let mut max_diff = 0i32;
    let mut y_mse = 0.0f64;
    let mut y_abs = 0.0f64;
    let luma = |p: &[u8], i: usize| -> f64 {
        0.299 * p[i] as f64 + 0.587 * p[i + 1] as f64 + 0.114 * p[i + 2] as f64
    };
    let (w, h) = (refp.width() as i32, refp.height() as i32);
    let (mut bx0, mut by0, mut bx1, mut by1) = (w, h, -1i32, -1i32);
    let mut big = 0usize;
    for i in (0..r.len()).step_by(4) {
        let mut worst = 0i32;
        for c in 0..3 {
            let d = r[i + c] as i32 - t[i + c] as i32;
            mse_acc += (d * d) as f64;
            abs_acc += d.abs() as f64;
            max_diff = max_diff.max(d.abs());
            worst = worst.max(d.abs());
        }
        let dy = luma(r, i) - luma(t, i);
        y_mse += dy * dy;
        y_abs += dy.abs();
        if worst > 32 {
            big += 1;
            let px = (i / 4) as i32 % w;
            let py = (i / 4) as i32 / w;
            bx0 = bx0.min(px);
            by0 = by0.min(py);
            bx1 = bx1.max(px);
            by1 = by1.max(py);
        }
    }
    let mse = mse_acc / (n * 3.0);
    let psnr = if mse <= 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() };
    println!(
        "{} vs {}: PSNR={:.2} dB, MAE={:.2}, max_diff={}",
        a[0],
        a[1],
        psnr,
        abs_acc / (n * 3.0),
        max_diff
    );
    let ymse = y_mse / n;
    let ypsnr = if ymse <= 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / ymse).log10() };
    println!("luma: PSNR={:.2} dB, MAE={:.2}", ypsnr, y_abs / n);
    if big > 0 {
        println!("pixels with |diff|>32: {big} (bbox {bx0},{by0}..{bx1},{by1})");
    }
}
