mod capture;
mod history;
mod png;

use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use screenz_core::Rect;

const VERSION: &str = concat!(
    "screenz-cli ",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("SCREENZ_COMMIT"),
    ")"
);

const HELP: &str = concat!(
    "screenz-cli ",
    env!("CARGO_PKG_VERSION"),
    " - Screenz command-line capture tool\n",
    "\n",
    "USAGE:\n",
    "    screenz-cli capture <SOURCE> [--out <file.png>] [--json]\n",
    "    screenz-cli last [--json]\n",
    "    screenz-cli list [--limit <n>] [--json]\n",
    "    screenz-cli --version\n",
    "    screenz-cli --help\n",
    "\n",
    "CAPTURE SOURCES (choose exactly one):\n",
    "    --window <title part>   First visible non-minimized window whose title contains text\n",
    "    --hwnd <n>              Window handle as decimal or 0x hex integer\n",
    "    --active                Current foreground window\n",
    "    --region x,y,w,h        Desktop rectangle in physical pixels\n",
    "    --monitor <n>           1-based display index (1 is the primary display)\n",
    "\n",
    "OPTIONS:\n",
    "    --out <file.png>        Write PNG to this path (replaces an existing .png file).\n",
    "                            Without --out, captures are saved into Screenz History and\n",
    "                            count toward its limits (requires History to be on).\n",
    "    --limit <n>             Maximum number of captures returned by list (n >= 1)\n",
    "    --json                  Print one JSON object instead of plain file paths\n",
    "\n",
    "OUTPUT:\n",
    "    Plain text prints one full absolute file path per line.\n",
    "    --json prints one JSON object with: path, width, height, scale, source, time (UTC).\n",
    "    For list --json, the object is {\"items\":[...]}.\n",
    "\n",
    "WINDOW CAPTURE METHOD AND LIMITS:\n",
    "    Window capture (--window, --hwnd, --active) uses Windows Graphics Capture (CreateForWindow)\n",
    "    with per-monitor DPI awareness and no input, window move, or activation:\n",
    "    - Covered windows: captured cleanly without moving or raising them.\n",
    "    - Minimized windows: cannot be captured; returns exit code 1.\n",
    "    - Protected windows (display affinity such as WDA_MONITOR): cannot be captured; exit code 1.\n",
    "    - Transparent window corners: saved as 32-bit RGBA PNG when present (opaque RGB otherwise).\n",
    "    - Yellow border: disabled on Windows 11; Windows 10 may show a brief capture border.\n",
    "    - Elevated windows cannot be captured from a standard user process.\n",
    "    Monitor and region capture use Desktop Duplication and rotate displays upright.\n",
    "\n",
    "EXIT CODES:\n",
    "    0  Success\n",
    "    1  Capture, file, or History failure\n",
    "    2  Invalid arguments\n",
);

#[derive(Debug, PartialEq, Eq)]
enum SourceArg {
    Window(String),
    Hwnd(String),
    Active,
    Region(Rect),
    Monitor(usize),
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    Help,
    Capture {
        source: SourceArg,
        out: Option<PathBuf>,
        json: bool,
    },
    Last {
        json: bool,
    },
    List {
        limit: Option<usize>,
        json: bool,
    },
}

#[derive(Debug)]
struct CliError {
    code: u8,
    message: String,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 2,
            message: message.into(),
        }
    }
    fn runtime(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }
}

/// Replaces control characters (C0, DEL, C1, including ESC sequences) with spaces so plain-text
/// terminal output cannot be manipulated by untrusted window titles.
fn sanitize_terminal_text(s: &str) -> String {
    s.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

fn write_line_safe(mut out: impl Write, line: &str) {
    if let Err(e) = writeln!(out, "{line}")
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = e;
    }
}

fn require_utf8(arg: &OsString) -> Result<&str, CliError> {
    arg.to_str()
        .ok_or_else(|| CliError::usage("Arguments must be valid Unicode."))
}

fn parse_args(args: &[OsString]) -> Result<Command, CliError> {
    let Some(first) = args.first() else {
        return Err(CliError::usage(
            "Missing command. Run 'screenz-cli --help' for usage.",
        ));
    };
    let first_str = require_utf8(first)?;
    match first_str {
        "--version" | "-V" => {
            if args.len() == 1 {
                Ok(Command::Version)
            } else {
                Err(CliError::usage(
                    "--version does not accept extra arguments.",
                ))
            }
        }
        "--help" | "-h" | "help" => {
            if args.len() == 1 {
                Ok(Command::Help)
            } else {
                Err(CliError::usage("--help does not accept extra arguments."))
            }
        }
        "capture" => parse_capture(&args[1..]),
        "last" => parse_last(&args[1..]),
        "list" => parse_list(&args[1..]),
        other if other.starts_with('-') => Err(CliError::usage(format!(
            "Unknown option '{other}'. Run 'screenz-cli --help' for usage."
        ))),
        other => Err(CliError::usage(format!(
            "Unknown command '{other}'. Expected capture, last, or list."
        ))),
    }
}

fn parse_capture(args: &[OsString]) -> Result<Command, CliError> {
    if args.len() == 1 && matches!(args[0].to_str(), Some("--help" | "-h")) {
        return Ok(Command::Help);
    }
    let mut source: Option<SourceArg> = None;
    let mut out: Option<PathBuf> = None;
    let mut json = false;
    let mut i = 0;

    let set_source = |slot: &mut Option<SourceArg>, next: SourceArg| -> Result<(), CliError> {
        if slot.is_some() {
            return Err(CliError::usage(
                "Choose only one capture source (--window, --hwnd, --active, --region, or --monitor).",
            ));
        }
        *slot = Some(next);
        Ok(())
    };

    while i < args.len() {
        match require_utf8(&args[i])? {
            "--help" | "-h" => {
                return Err(CliError::usage("--help does not accept extra arguments."));
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--active" => {
                set_source(&mut source, SourceArg::Active)?;
                i += 1;
            }
            "--window" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("--window requires a title substring."))?;
                let val = require_utf8(raw)?;
                if val.is_empty() {
                    return Err(CliError::usage("--window title substring cannot be empty."));
                }
                set_source(&mut source, SourceArg::Window(val.to_string()))?;
                i += 2;
            }
            "--hwnd" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("--hwnd requires a window handle integer."))?;
                let val = require_utf8(raw)?;
                capture::parse_hwnd(val).map_err(CliError::usage)?;
                set_source(&mut source, SourceArg::Hwnd(val.to_string()))?;
                i += 2;
            }
            "--region" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("--region requires x,y,w,h."))?;
                let val = require_utf8(raw)?;
                let rect = capture::parse_region(val).map_err(CliError::usage)?;
                set_source(&mut source, SourceArg::Region(rect))?;
                i += 2;
            }
            "--monitor" => {
                let raw = args.get(i + 1).ok_or_else(|| {
                    CliError::usage("--monitor requires a 1-based display index.")
                })?;
                let val = require_utf8(raw)?;
                let n = val
                    .parse::<usize>()
                    .ok()
                    .filter(|&v| v >= 1)
                    .ok_or_else(|| {
                        CliError::usage(format!(
                            "Invalid monitor index '{val}'. Expected an integer >= 1."
                        ))
                    })?;
                set_source(&mut source, SourceArg::Monitor(n))?;
                i += 2;
            }
            "--out" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("--out requires a file path."))?;
                if val.is_empty() {
                    return Err(CliError::usage("--out path cannot be empty."));
                }
                if out.is_some() {
                    return Err(CliError::usage("--out cannot be specified more than once."));
                }
                out = Some(PathBuf::from(val));
                i += 2;
            }
            other => {
                return Err(CliError::usage(format!(
                    "Unexpected argument '{other}' for capture."
                )));
            }
        }
    }

    let source = source.ok_or_else(|| {
        CliError::usage(
            "capture requires one source: --window, --hwnd, --active, --region, or --monitor.",
        )
    })?;
    Ok(Command::Capture { source, out, json })
}

fn parse_last(args: &[OsString]) -> Result<Command, CliError> {
    if args.len() == 1 && matches!(args[0].to_str(), Some("--help" | "-h")) {
        return Ok(Command::Help);
    }
    let mut json = false;
    for arg in args {
        match require_utf8(arg)? {
            "--help" | "-h" => {
                return Err(CliError::usage("--help does not accept extra arguments."));
            }
            "--json" => json = true,
            other => {
                return Err(CliError::usage(format!(
                    "Unexpected argument '{other}' for last."
                )));
            }
        }
    }
    Ok(Command::Last { json })
}

fn parse_list(args: &[OsString]) -> Result<Command, CliError> {
    if args.len() == 1 && matches!(args[0].to_str(), Some("--help" | "-h")) {
        return Ok(Command::Help);
    }
    let mut limit = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match require_utf8(&args[i])? {
            "--help" | "-h" => {
                return Err(CliError::usage("--help does not accept extra arguments."));
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--limit" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("--limit requires a positive integer."))?;
                let val = require_utf8(raw)?;
                let n = val
                    .parse::<usize>()
                    .ok()
                    .filter(|&v| v >= 1)
                    .ok_or_else(|| {
                        CliError::usage(format!(
                            "Invalid --limit '{val}'. Expected an integer >= 1."
                        ))
                    })?;
                if limit.is_some() {
                    return Err(CliError::usage(
                        "--limit cannot be specified more than once.",
                    ));
                }
                limit = Some(n);
                i += 2;
            }
            other => {
                return Err(CliError::usage(format!(
                    "Unexpected argument '{other}' for list."
                )));
            }
        }
    }
    Ok(Command::List { limit, json })
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_scale_json(scale: Option<f64>) -> String {
    match scale {
        Some(s) => {
            let formatted = format!("{s:.2}");
            let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
            if trimmed.contains('.') {
                trimmed.to_string()
            } else {
                format!("{trimmed}.0")
            }
        }
        None => "null".to_string(),
    }
}

fn format_record_json(
    path: &std::path::Path,
    width: u32,
    height: u32,
    scale: Option<f64>,
    source: &str,
    time_utc: &str,
) -> String {
    format!(
        "{{\"path\":{},\"width\":{},\"height\":{},\"scale\":{},\"source\":{},\"time\":{}}}",
        json_escape(&path.to_string_lossy()),
        width,
        height,
        format_scale_json(scale),
        json_escape(source),
        json_escape(time_utc),
    )
}

fn run(cmd: Command) -> Result<String, CliError> {
    match cmd {
        Command::Version => Ok(VERSION.to_string()),
        Command::Help => Ok(HELP.trim_end().to_string()),
        Command::Capture { source, out, json } => {
            // Validate output destination (or History enabled setting) BEFORE starting any capture.
            let validated_out = match out {
                Some(dest) => Some(
                    history::validate_out_path(&dest)
                        .map_err(|(code, message)| CliError { code, message })?,
                ),
                None => {
                    let cfg = history::config_path().map_err(CliError::runtime)?;
                    match history::history_config_state(&cfg) {
                        history::HistoryConfigState::Enabled => None,
                        history::HistoryConfigState::Disabled => {
                            return Err(CliError::runtime(
                                "Screenz History is turned off in Settings. Use --out <file.png> to save the capture.",
                            ));
                        }
                        history::HistoryConfigState::Invalid => {
                            return Err(CliError::runtime(
                                "Screenz configuration is unreadable or invalid, so History cannot be used. Use --out <file.png> to save the capture.",
                            ));
                        }
                    }
                }
            };

            let _ = screenz_win::enable_per_monitor_dpi_v2();
            let captured = match source {
                SourceArg::Window(part) => {
                    let matched =
                        capture::find_window_by_title(&part).map_err(CliError::runtime)?;
                    if matched.match_count > 1 {
                        let safe_part = sanitize_terminal_text(&part);
                        let safe_title = sanitize_terminal_text(&matched.title);
                        write_line_safe(
                            io::stderr().lock(),
                            &format!(
                                "warning: {} windows matched '{safe_part}'; capturing the first match ('{safe_title}').",
                                matched.match_count
                            ),
                        );
                    }
                    capture::capture_window(matched.hwnd).map_err(CliError::runtime)?
                }
                SourceArg::Hwnd(raw) => {
                    let hwnd = capture::parse_hwnd(&raw).map_err(CliError::usage)?;
                    capture::capture_window(hwnd).map_err(CliError::runtime)?
                }
                SourceArg::Active => {
                    let hwnd = capture::active_window().map_err(CliError::runtime)?;
                    capture::capture_window(hwnd).map_err(CliError::runtime)?
                }
                SourceArg::Region(rect) => {
                    capture::capture_region(rect).map_err(CliError::runtime)?
                }
                SourceArg::Monitor(n) => capture::capture_monitor(n).map_err(CliError::runtime)?,
            };
            let width = captured.image.width();
            let height = captured.image.height();
            let png_bytes = png::encode_png(&captured.image, captured.preserve_premul_alpha)
                .map_err(CliError::runtime)?;
            let (saved_path, ticks) = match validated_out {
                Some(abs_dest) => {
                    let abs = history::write_explicit_png(&abs_dest, &png_bytes)
                        .map_err(CliError::runtime)?;
                    (abs, history::utc_now())
                }
                None => {
                    let dir = history::history_dir().map_err(CliError::runtime)?;
                    history::write_history_png(&dir, width, height, &png_bytes)
                        .map_err(CliError::runtime)?
                }
            };
            let time_utc = history::format_utc(ticks);
            if json {
                Ok(format_record_json(
                    &saved_path,
                    width,
                    height,
                    Some(captured.scale),
                    &captured.source,
                    &time_utc,
                ))
            } else {
                Ok(saved_path.to_string_lossy().into_owned())
            }
        }
        Command::Last { json } => {
            let dir = history::history_dir().map_err(CliError::runtime)?;
            let entries = history::scan_history(&dir).map_err(CliError::runtime)?;
            let Some(newest) = entries.first() else {
                return Err(CliError::runtime("No captures found in Screenz History."));
            };
            if json {
                let time_utc = history::format_utc(newest.key.ticks);
                Ok(format_record_json(
                    &newest.path,
                    newest.key.width,
                    newest.key.height,
                    None,
                    "history",
                    &time_utc,
                ))
            } else {
                Ok(newest.path.to_string_lossy().into_owned())
            }
        }
        Command::List { limit, json } => {
            let dir = history::history_dir().map_err(CliError::runtime)?;
            let mut entries = history::scan_history(&dir).map_err(CliError::runtime)?;
            if let Some(n) = limit {
                entries.truncate(n);
            }
            if json {
                let items: Vec<String> = entries
                    .iter()
                    .map(|e| {
                        let time_utc = history::format_utc(e.key.ticks);
                        format_record_json(
                            &e.path,
                            e.key.width,
                            e.key.height,
                            None,
                            "history",
                            &time_utc,
                        )
                    })
                    .collect();
                Ok(format!("{{\"items\":[{}]}}", items.join(",")))
            } else {
                let lines: Vec<String> = entries
                    .iter()
                    .map(|e| e.path.to_string_lossy().into_owned())
                    .collect();
                Ok(lines.join("\n"))
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match parse_args(&args).and_then(run) {
        Ok(output) => {
            if !output.is_empty() {
                write_line_safe(io::stdout().lock(), &output);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            let safe = sanitize_terminal_text(&err.message);
            write_line_safe(io::stderr().lock(), &format!("error: {safe}"));
            ExitCode::from(err.code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    fn vec_os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_all_valid_commands_and_rejects_bad_args_with_exit_2() {
        assert_eq!(
            parse_args(&vec_os(&["--version"])).ok(),
            Some(Command::Version)
        );
        assert_eq!(parse_args(&vec_os(&["--help"])).ok(), Some(Command::Help));
        assert_eq!(
            parse_args(&vec_os(&["capture", "--help"])).ok(),
            Some(Command::Help)
        );
        assert_eq!(
            parse_args(&vec_os(&["last", "--json"])).ok(),
            Some(Command::Last { json: true })
        );
        assert_eq!(
            parse_args(&vec_os(&["list", "--limit", "5", "--json"])).ok(),
            Some(Command::List {
                limit: Some(5),
                json: true
            })
        );
        assert_eq!(
            parse_args(&vec_os(&[
                "capture", "--window", "Notepad", "--out", "out.png", "--json"
            ]))
            .ok(),
            Some(Command::Capture {
                source: SourceArg::Window("Notepad".into()),
                out: Some(PathBuf::from("out.png")),
                json: true,
            })
        );
        assert_eq!(
            parse_args(&vec_os(&["capture", "--region", "0,0,640,480"])).ok(),
            Some(Command::Capture {
                source: SourceArg::Region(Rect::new(0, 0, 640, 480)),
                out: None,
                json: false,
            })
        );
        assert_eq!(
            parse_args(&vec_os(&["capture", "--monitor", "1"])).ok(),
            Some(Command::Capture {
                source: SourceArg::Monitor(1),
                out: None,
                json: false,
            })
        );

        for bad in [
            &[][..],
            &["bogus"],
            &["--version", "extra"],
            &["--help", "extra"],
            &["help", "extra"],
            &["capture", "--help", "--active"],
            &["last", "--help", "--json"],
            &["list", "--help", "--limit", "1"],
            &["capture"],
            &["capture", "--active", "--monitor", "1"],
            &["capture", "--monitor", "0"],
            &["capture", "--region", "1,2,0,4"],
            &["list", "--limit", "0"],
            &["last", "--extra"],
        ] {
            let err = parse_args(&vec_os(bad)).unwrap_err();
            assert_eq!(err.code, 2, "expected exit code 2 for {bad:?}");
        }
    }

    #[test]
    fn invalid_unicode_arguments_return_exit_2_without_panicking() {
        // Lone UTF-16 high surrogate 0xD800 is not valid Unicode.
        let bad_os = OsString::from_wide(&[0xD800]);
        let err = parse_args(std::slice::from_ref(&bad_os)).unwrap_err();
        assert_eq!(err.code, 2);

        let err2 = parse_args(&[
            OsString::from("capture"),
            OsString::from("--window"),
            bad_os,
        ])
        .unwrap_err();
        assert_eq!(err2.code, 2);
    }

    #[test]
    fn help_text_preserves_indentation_and_documents_key_rules() {
        assert!(HELP.contains("\n    screenz-cli capture <SOURCE>"));
        assert!(HELP.contains("\n    --window <title part>"));
        assert!(HELP.contains("replaces an existing .png file"));
        assert!(HELP.contains("count toward its limits"));
        assert!(HELP.contains("WDA_MONITOR"));
        assert!(HELP.contains("32-bit RGBA PNG"));
    }

    #[test]
    fn sanitizes_control_characters_in_plain_text_and_handles_broken_pipe() {
        let dirty = "Win\x1b[31mRed\x07\r\n\u{007f}\u{009b}End";
        let clean = sanitize_terminal_text(dirty);
        assert!(!clean.chars().any(char::is_control));
        assert!(clean.contains("[31mRed"));
        assert!(clean.ends_with("End"));

        struct BrokenPipeWriter;
        impl Write for BrokenPipeWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed pipe"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        // Must not panic on closed output pipe.
        write_line_safe(BrokenPipeWriter, "hello");
    }

    #[test]
    fn json_escaping_handles_windows_paths_and_quotes() {
        let j = format_record_json(
            std::path::Path::new(r#"C:\Users\demo\AppData\screenz.png"#),
            1920,
            1080,
            Some(1.5),
            "Doc \"A\" \\ \x1bTest",
            "2026-12-18T19:00:00Z",
        );
        assert!(j.contains(r#""path":"C:\\Users\\demo\\AppData\\screenz.png""#));
        assert!(j.contains(r#""width":1920,"height":1080,"scale":1.5"#));
        assert!(j.contains(r#""source":"Doc \"A\" \\ \u001bTest""#));
        assert!(j.contains(r#""time":"2026-12-18T19:00:00Z""#));
    }
}
