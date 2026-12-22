//! Shared image delivery: clipboard, PNG (explicit path or default directory),
//! history bookkeeping and pinning. Used by the overlay, scrolling capture and
//! future features so every entry point behaves identically.

use std::path::PathBuf;

use tiny_skia::Pixmap;

use crate::capture;
use crate::cli::RunOptions;
use crate::config::Config;
use crate::{history, pin};

/// Deliver a finished image according to config + CLI overrides.
/// Errors are collected into `errors` instead of aborting, so a clipboard
/// failure does not prevent the PNG from being written (and vice versa).
pub fn deliver_image(
    pix: Pixmap,
    cfg: &Config,
    run: &RunOptions,
    pin_after: bool,
    pin_x: i32,
    pin_y: i32,
    errors: &mut Vec<String>,
) {
    let w = pix.width() as i32;
    let h = pix.height() as i32;

    if run.copy.unwrap_or(cfg.copy_to_clipboard) {
        if capture::copy_rgba_to_clipboard(w, h, pix.data()) {
            crate::log(&format!("clipboard ok {}x{}", w, h));
        } else {
            errors.push("写入剪贴板失败".into());
        }
    }

    if let Some(path) = run.output.clone() {
        // Explicit --output: always write exactly there, never touch the default dir or history.
        match capture::save_png_to(&pix, &path) {
            Ok(()) => crate::log(&format!("saved {}", path.display())),
            Err(e) => errors.push(e),
        }
    } else {
        let mut saved: Option<PathBuf> = None;
        if run.save.unwrap_or(cfg.save_to_file) {
            match capture::save_png(&pix, &cfg.resolve_save_dir()) {
                Ok(path) => {
                    crate::log(&format!("saved {}", path.display()));
                    saved = Some(path);
                }
                Err(e) => errors.push(e),
            }
        }
        // History is a desktop feature; CLI hosts manage their own files.
        if !run.cli && cfg.history_limit > 0 {
            let hist_path = match saved {
                Some(p) => Some(p),
                None => match capture::save_png(&pix, &history::history_dir()) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        errors.push(e);
                        None
                    }
                },
            };
            if let Some(p) = hist_path {
                history::record(&p, pix.width(), pix.height(), cfg.history_limit);
            }
        }
    }

    if pin_after || run.pin {
        pin::open(pix, pin_x, pin_y);
    }
}
