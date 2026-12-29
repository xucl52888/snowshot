//! Command-line options (pure parsing, unit-testable) and the process-wide
//! run options shared with the overlay / pin modules.

use std::path::PathBuf;

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 1;
pub const EXIT_CANCELLED: i32 = 2;
pub const EXIT_FAILED: i32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Interactive box selection over the frozen desktop.
    Region,
    /// Non-interactive capture of the whole virtual desktop (all monitors).
    Fullscreen,
    /// Non-interactive capture of the primary monitor.
    Primary,
    /// Interactive box selection, then automatic scrolling capture.
    Scroll,
    /// Interactive box selection, then screen recording to MP4 (video only).
    Record,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CliOptions {
    pub mode: Mode,
    pub output: Option<PathBuf>,
    pub copy: Option<bool>,
    pub save: Option<bool>,
    pub pin: bool,
    /// Recognise text instead of exporting an image (combination with `--output` writes the text).
    pub ocr: bool,
    /// Recording frame rate (fps); None = default.
    pub fps: Option<u32>,
    /// Recording time limit in seconds; None = unlimited.
    pub duration: Option<u32>,
    /// Recording encoder preference: "software" | "auto".
    pub encoder: Option<String>,
    /// Recording constant QP (0 = disable, 1-51 = constant QP value).
    pub qp: Option<u32>,
    /// Recording container: "mp4" | "gif"; None = follow config.
    pub record_format: Option<String>,
    pub help: bool,
    pub version: bool,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            mode: Mode::Region,
            output: None,
            copy: None,
            save: None,
            pin: false,
            ocr: false,
            fps: None,
            duration: None,
            encoder: None,
            qp: None,
            record_format: None,
            help: false,
            version: false,
        }
    }
}

/// Process-wide options derived from the command line. The default (all `None`,
/// `cli = false`) is tray mode: everything follows `config.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunOptions {
    pub cli: bool,
    pub output: Option<PathBuf>,
    pub copy: Option<bool>,
    pub save: Option<bool>,
    pub pin: bool,
    /// Selection should hand over to scrolling capture automatically.
    pub scroll: bool,
    /// Finish runs OCR instead of image delivery.
    pub ocr: bool,
    /// Recording: selection hands over to the screen recorder.
    pub record: bool,
    /// Recording frame rate override.
    pub fps: Option<u32>,
    /// Recording time limit in seconds (0 = unlimited).
    pub record_secs: u32,
    /// Recording encoder preference override ("software" | "auto").
    pub encoder: Option<String>,
    /// Recording constant QP override (0 = disable, 1-51).
    pub qp: Option<u32>,
    /// Recording container override: `Some(true)` = GIF, `Some(false)` = MP4,
    /// `None` = follow config.
    pub gif: Option<bool>,
}

impl From<&CliOptions> for RunOptions {
    fn from(o: &CliOptions) -> Self {
        Self {
            cli: true,
            output: o.output.clone(),
            copy: o.copy,
            save: o.save,
            pin: o.pin,
            scroll: o.mode == Mode::Scroll,
            ocr: o.ocr,
            record: o.mode == Mode::Record,
            fps: o.fps,
            record_secs: o.duration.unwrap_or(0),
            encoder: o.encoder.clone(),
            qp: o.qp,
            gif: o.record_format.as_deref().map(|f| f == "gif"),
        }
    }
}

pub fn usage() -> &'static str {
    "RustShot - 原生 Rust 截图工具

用法:
  rustshot.exe                         常驻托盘，按热键（默认 F1）截图
  rustshot.exe [选项]                  命令行模式（不进入托盘，不占用单实例互斥体）

选项:
  -o, --output <PATH>     把结果 PNG 写到指定路径（覆盖已有文件；不写入默认目录和历史）
      --copy[=BOOL]       完成后写入剪贴板（省略 BOOL 等于 true；默认取 config.json）
      --no-copy           完成后不写剪贴板
      --save / --no-save  是否保存到默认截图目录（默认取 config.json）；指定 --output 时忽略
      --fullscreen        不弹覆盖层，直接截取整个虚拟桌面（所有显示器）
      --primary           不弹覆盖层，直接截取主显示器
      --region            交互框选（默认）
      --scroll            交互框选后自动开始长截图（滚动拼接）；Enter/✓ 完成，Esc/✕ 取消
      --record            交互框选后开始录屏（默认 H.264 MP4，仅画面无声音）；Enter/✓ 完成，Esc/✕ 取消
      --gif               录屏输出 GIF（等价于 --record --format gif；默认 10fps）
      --format <FMT>      录屏格式：mp4（默认）| gif
      --fps <N>           录屏帧率（MP4 默认 20，GIF 默认 10 且上限 30；范围 5–60）
      --duration <SEC>    录屏时长上限（秒，0 = 不限）；到点自动保存
      --encoder <MODE>    录屏编码器：auto（默认，优先使用硬件编码器，画质更好）| software（强制软件编码）
      --qp <N>            录屏恒定 QP（1–51，默认 10，越小越清晰/体积越大；0 = 关闭恒定 QP）
      --mode <MODE>       region | fullscreen | primary | scroll | record
      --ocr               文字识别：输出识别文本而非图片（配合 --output 写入 UTF-8 文本文件，
                          未指定 --output 时打印到标准输出）；由 Windows.Media.Ocr 提供
      --pin               完成后把图片贴到屏幕上；关闭贴图后进程才退出
  -h, --help              显示本帮助
  -V, --version           显示版本号

退出码:
  0  成功
  1  命令行参数错误
  2  用户取消（Esc / 右键 / ✕）
  3  抓屏、导出或写入失败

示例:
  rustshot.exe --fullscreen --output \"C:\\temp\\shot.png\" --copy=false
  rustshot.exe --region --output shot.png --no-copy
  rustshot.exe --fullscreen --pin
"
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_mode(s: &str) -> Option<Mode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "region" => Some(Mode::Region),
        "fullscreen" | "full" | "all" => Some(Mode::Fullscreen),
        "primary" | "main" => Some(Mode::Primary),
        "scroll" | "long" => Some(Mode::Scroll),
        "record" | "video" => Some(Mode::Record),
        _ => None,
    }
}

fn take_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    match args.get(*i) {
        Some(v) if !v.is_empty() => Ok(v.clone()),
        _ => Err(format!("{flag} 需要一个参数")),
    }
}

fn parse_encoder(s: &str) -> Result<String, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "software" | "sw" => Ok("software".to_string()),
        "auto" | "hardware" | "hw" => Ok("auto".to_string()),
        _ => Err(format!("无效的编码器: {s}（可选 auto / software）")),
    }
}

fn parse_format(s: &str) -> Result<String, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "mp4" | "video" => Ok("mp4".to_string()),
        "gif" | "animation" => Ok("gif".to_string()),
        _ => Err(format!("无效的录屏格式: {s}（可选 mp4 / gif）")),
    }
}

fn parse_qp(s: &str) -> Result<u32, String> {
    let n: u32 = s.parse().map_err(|_| format!("无效的 QP 值: {s}"))?;
    if n > 51 {
        return Err(format!("QP 需在 0–51 之间: {s}"));
    }
    Ok(n)
}

/// Parse CLI arguments (without argv[0]). Empty slice is not an error here;
/// the caller decides whether no arguments means tray mode.
pub fn parse(args: &[String]) -> Result<CliOptions, String> {
    let mut o = CliOptions::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => o.help = true,
            "-V" | "--version" => o.version = true,
            "-o" | "--output" => {
                let v = take_value(args, &mut i, "--output")?;
                o.output = Some(PathBuf::from(v));
            }
            "--copy" => o.copy = Some(true),
            "--no-copy" => o.copy = Some(false),
            "--save" => o.save = Some(true),
            "--no-save" => o.save = Some(false),
            "--fullscreen" => o.mode = Mode::Fullscreen,
            "--primary" => o.mode = Mode::Primary,
            "--region" => o.mode = Mode::Region,
            "--scroll" => o.mode = Mode::Scroll,
            "--record" => o.mode = Mode::Record,
            "--gif" => o.record_format = Some("gif".to_string()),
            "--ocr" => o.ocr = true,
            "--pin" => o.pin = true,
            "--mode" => {
                let v = take_value(args, &mut i, "--mode")?;
                o.mode = parse_mode(&v).ok_or_else(|| format!("无效的模式: {v}（可选 region / fullscreen / primary / scroll）"))?;
            }
            "--fps" => {
                let v = take_value(args, &mut i, "--fps")?;
                let n: u32 = v.parse().map_err(|_| format!("无效的帧率: {v}"))?;
                if !(5..=60).contains(&n) {
                    return Err(format!("帧率需在 5–60 之间: {v}"));
                }
                o.fps = Some(n);
            }
            "--duration" => {
                let v = take_value(args, &mut i, "--duration")?;
                let n: u32 = v.parse().map_err(|_| format!("无效的时长（秒）: {v}"))?;
                if n > 3600 {
                    return Err(format!("时长上限 3600 秒: {v}"));
                }
                o.duration = Some(n);
            }
            "--encoder" => {
                let v = take_value(args, &mut i, "--encoder")?;
                o.encoder = Some(parse_encoder(&v)?);
            }
            "--qp" => {
                let v = take_value(args, &mut i, "--qp")?;
                o.qp = Some(parse_qp(&v)?);
            }
            "--format" => {
                let v = take_value(args, &mut i, "--format")?;
                o.record_format = Some(parse_format(&v)?);
            }
            _ => {
                if let Some(v) = a.strip_prefix("--output=") {
                    if v.is_empty() {
                        return Err("--output 需要一个非空路径".into());
                    }
                    o.output = Some(PathBuf::from(v));
                } else if let Some(v) = a.strip_prefix("--mode=") {
                    o.mode = parse_mode(v)
                        .ok_or_else(|| format!("无效的模式: {v}（可选 region / fullscreen / primary / scroll）"))?;
                } else if let Some(v) = a.strip_prefix("--copy=") {
                    o.copy = Some(parse_bool(v).ok_or_else(|| format!("无效的布尔值: {v}"))?);
                } else if let Some(v) = a.strip_prefix("--save=") {
                    o.save = Some(parse_bool(v).ok_or_else(|| format!("无效的布尔值: {v}"))?);
                } else if let Some(v) = a.strip_prefix("--fps=") {
                    let n: u32 = v.parse().map_err(|_| format!("无效的帧率: {v}"))?;
                    if !(5..=60).contains(&n) {
                        return Err(format!("帧率需在 5–60 之间: {v}"));
                    }
                    o.fps = Some(n);
                } else if let Some(v) = a.strip_prefix("--duration=") {
                    let n: u32 = v.parse().map_err(|_| format!("无效的时长（秒）: {v}"))?;
                    if n > 3600 {
                        return Err(format!("时长上限 3600 秒: {v}"));
                    }
                    o.duration = Some(n);
                } else if let Some(v) = a.strip_prefix("--encoder=") {
                    o.encoder = Some(parse_encoder(v)?);
                } else if let Some(v) = a.strip_prefix("--qp=") {
                    o.qp = Some(parse_qp(v)?);
                } else if let Some(v) = a.strip_prefix("--format=") {
                    o.record_format = Some(parse_format(v)?);
                } else {
                    return Err(format!("未知参数: {a}"));
                }
            }
        }
        i += 1;
    }
    // `--gif` / `--format gif` on its own implies recording mode.
    if o.record_format.as_deref() == Some("gif") && o.mode == Mode::Region {
        o.mode = Mode::Record;
    }
    // Reject the same output path being given twice with different meanings is
    // unnecessary; last one wins, which is what the loop above already does.
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<CliOptions, String> {
        let v: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        parse(&v)
    }

    #[test]
    fn empty_args_is_default() {
        let o = p(&[]).unwrap();
        assert_eq!(o, CliOptions::default());
        assert_eq!(o.mode, Mode::Region);
        assert!(!o.pin);
        assert!(o.output.is_none());
        let run = RunOptions::from(&o);
        assert!(run.cli);
        assert_eq!(
            run,
            RunOptions {
                cli: true,
                output: None,
                copy: None,
                save: None,
                pin: false,
                scroll: false,
                ocr: false,
                record: false,
                fps: None,
                record_secs: 0,
                encoder: None,
                qp: None,
                gif: None,
            }
        );
    }

    #[test]
    fn lightbox_style_invocation() {
        let o = p(&["--output", "C:\\out\\shot.png", "--no-copy"]).unwrap();
        assert_eq!(o.output, Some(PathBuf::from("C:\\out\\shot.png")));
        assert_eq!(o.copy, Some(false));
        assert_eq!(o.mode, Mode::Region);
    }

    #[test]
    fn fullscreen_with_equals_and_copy_flag() {
        let o = p(&["--fullscreen", "--output=D:\\a b\\x.png", "--copy=false", "--pin"]).unwrap();
        assert_eq!(o.mode, Mode::Fullscreen);
        assert_eq!(o.output, Some(PathBuf::from("D:\\a b\\x.png")));
        assert_eq!(o.copy, Some(false));
        assert!(o.pin);
    }

    #[test]
    fn short_output_and_save_flags() {
        let o = p(&["-o", "x.png", "--no-save", "--copy"]).unwrap();
        assert_eq!(o.output, Some(PathBuf::from("x.png")));
        assert_eq!(o.save, Some(false));
        assert_eq!(o.copy, Some(true));
    }

    #[test]
    fn mode_forms() {
        assert_eq!(p(&["--mode=primary"]).unwrap().mode, Mode::Primary);
        assert_eq!(p(&["--mode", "fullscreen"]).unwrap().mode, Mode::Fullscreen);
        assert_eq!(p(&["--primary", "--region"]).unwrap().mode, Mode::Region);
        assert!(p(&["--mode=zoom"]).is_err());
        assert!(p(&["--mode"]).is_err());
    }

    #[test]
    fn errors_are_reported() {
        assert!(p(&["--bogus"]).is_err());
        assert!(p(&["--output"]).is_err());
        assert!(p(&["--output="]).is_err());
        assert!(p(&["--copy=maybe"]).is_err());
        assert!(p(&["--save=2"]).is_ok() == false);
    }

    #[test]
    fn scroll_and_ocr_flags() {
        let o = p(&["--scroll", "--output", "long.png", "--no-copy"]).unwrap();
        assert_eq!(o.mode, Mode::Scroll);
        assert!(!o.ocr);
        assert!(RunOptions::from(&o).scroll);
        assert!(!RunOptions::from(&o).ocr);

        let o = p(&["--mode=scroll"]).unwrap();
        assert_eq!(o.mode, Mode::Scroll);

        let o = p(&["--region", "--ocr", "--output", "t.txt", "--no-copy"]).unwrap();
        assert!(o.ocr);
        assert_eq!(o.mode, Mode::Region);
        assert!(RunOptions::from(&o).ocr);
        assert!(!RunOptions::from(&o).scroll);

        let o = p(&["--fullscreen", "--ocr"]).unwrap();
        assert!(o.ocr);
        assert_eq!(o.mode, Mode::Fullscreen);
    }

    #[test]
    fn record_flags() {
        let o = p(&["--record", "--output", "a.mp4", "--fps", "15", "--duration", "10"]).unwrap();
        assert_eq!(o.mode, Mode::Record);
        assert_eq!(o.fps, Some(15));
        assert_eq!(o.duration, Some(10));
        let run = RunOptions::from(&o);
        assert!(run.record);
        assert!(!run.scroll);
        assert_eq!(run.fps, Some(15));
        assert_eq!(run.record_secs, 10);

        let o = p(&["--mode=record", "--fps=30", "--duration=0"]).unwrap();
        assert_eq!(o.mode, Mode::Record);
        assert_eq!(o.fps, Some(30));
        assert_eq!(o.duration, Some(0));
        assert_eq!(RunOptions::from(&o).record_secs, 0);

        // encoder preference
        let o = p(&["--record", "--encoder", "auto"]).unwrap();
        assert_eq!(o.encoder.as_deref(), Some("auto"));
        assert_eq!(RunOptions::from(&o).encoder.as_deref(), Some("auto"));
        let o = p(&["--record", "--encoder=hardware"]).unwrap();
        assert_eq!(o.encoder.as_deref(), Some("auto"));
        let o = p(&["--record", "--encoder", "sw"]).unwrap();
        assert_eq!(o.encoder.as_deref(), Some("software"));
        assert!(p(&["--encoder", "bogus"]).is_err());

        // constant QP
        let o = p(&["--record", "--qp", "22"]).unwrap();
        assert_eq!(o.qp, Some(22));
        assert_eq!(RunOptions::from(&o).qp, Some(22));
        let o = p(&["--record", "--qp=0"]).unwrap();
        assert_eq!(o.qp, Some(0));
        let o = p(&["--record", "--qp", "51"]).unwrap();
        assert_eq!(o.qp, Some(51));
        assert!(p(&["--qp", "52"]).is_err());
        assert!(p(&["--qp", "abc"]).is_err());

        // GIF output: --gif implies record mode, --format overrides, invalid rejected.
        let o = p(&["--gif", "--output", "a.gif"]).unwrap();
        assert_eq!(o.mode, Mode::Record);
        assert_eq!(o.record_format.as_deref(), Some("gif"));
        assert_eq!(o.output, Some(PathBuf::from("a.gif")));
        let run = RunOptions::from(&o);
        assert!(run.record);
        assert_eq!(run.gif, Some(true));

        let o = p(&["--format", "gif"]).unwrap();
        assert_eq!(o.mode, Mode::Record);
        assert_eq!(RunOptions::from(&o).gif, Some(true));

        let o = p(&["--record", "--format=mp4"]).unwrap();
        assert_eq!(o.mode, Mode::Record);
        assert_eq!(o.record_format.as_deref(), Some("mp4"));
        assert_eq!(RunOptions::from(&o).gif, Some(false));

        let o = p(&["--record"]).unwrap();
        assert_eq!(o.record_format, None);
        assert_eq!(RunOptions::from(&o).gif, None);

        assert!(p(&["--format", "webp"]).is_err());
        assert!(p(&["--format"]).is_err());
        assert!(p(&["--format=avi"]).is_err());

        // bounds
        assert!(p(&["--fps", "4"]).is_err());
        assert!(p(&["--fps", "61"]).is_err());
        assert!(p(&["--fps", "abc"]).is_err());
        assert!(p(&["--duration", "9999"]).is_err());
    }

    #[test]
    fn help_and_version() {
        assert!(p(&["--help"]).unwrap().help);
        assert!(p(&["-V"]).unwrap().version);
        assert!(usage().contains("--output"));
        assert!(usage().contains("退出码"));
    }
}
