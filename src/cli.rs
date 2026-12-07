//! Pure CLI argument parsing, `omarchy-startmenu` multi-call `argv[0]` shim translation, and
//! extension directory discovery for `runeshell`.

use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use runeshell_core::{MAX_PASSWORD_CHARS, MAX_TARGET_RENDER_DIM};
use runeshell_ipc::Request;
use runeshell_services::ThemeSource;
use runeshell_services::config::runeshell_config_dir;

/// Default width (in pixels) for the `runeshell debug-lock` preview window and PNG export.
pub const DEFAULT_DEBUG_LOCK_WIDTH: u32 = 1280;

/// Default height (in pixels) for the `runeshell debug-lock` preview window and PNG export.
pub const DEFAULT_DEBUG_LOCK_HEIGHT: u32 = 720;

/// Parsed CLI options for `runeshell debug-lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugLockOptions {
    pub width: u32,
    pub height: u32,
    pub bullets: usize,
    pub error: Option<String>,
    pub authenticating: bool,
    pub caps_lock: bool,
    pub out: Option<PathBuf>,
    pub theme: ThemeSource,
    pub wallpaper: Option<PathBuf>,
    pub no_wallpaper: bool,
    pub secondary: bool,
    pub username: Option<String>,
}

/// Result of parsing `runeshell debug-lock` CLI arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugLockCommand {
    /// `-h` or `--help` appeared in flag position.
    Help,
    /// Run the interactive preview or headless PNG export with the parsed options.
    Run(DebugLockOptions),
}

impl Default for DebugLockOptions {
    fn default() -> Self {
        Self {
            width: DEFAULT_DEBUG_LOCK_WIDTH,
            height: DEFAULT_DEBUG_LOCK_HEIGHT,
            bullets: 0,
            error: None,
            authenticating: false,
            caps_lock: false,
            out: None,
            theme: ThemeSource::OmarchyLive,
            wallpaper: None,
            no_wallpaper: false,
            secondary: false,
            username: None,
        }
    }
}

/// Parsed IPC request with an optional `--socket` override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIpcInvocation {
    pub socket: Option<PathBuf>,
    pub request: Request,
}

/// Returns `true` when `argv[0]`'s basename is `"omarchy-startmenu"`, activating the transparent
/// multi-call Start Menu CLI shim mode.
#[must_use]
pub fn is_startmenu_shim_argv0(argv0: &str) -> bool {
    Path::new(argv0)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "omarchy-startmenu")
}

/// Translates `omarchy-startmenu` CLI arguments into a unified `runeshell` IPC [`Request`].
///
/// Supported commands:
/// `toggle [route]`, `summon [route]`, `show [route]`, `close`, `hide`, `refresh`, `pin <id>`,
/// `unpin <id>`, `settings [page]`, `status`, `ping`, `quit` (with optional leading
/// `--socket <path>`).
///
/// # Errors
/// Returns an error when required arguments are missing or an unknown command is given.
pub fn parse_startmenu_shim_args(args: &[String]) -> Result<ParsedIpcInvocation> {
    let (socket, rest) = split_leading_socket(args)?;
    let Some((cmd, tail)) = rest.split_first() else {
        bail!("missing omarchy-startmenu command");
    };

    let request = match cmd.as_str() {
        "toggle" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "toggle".to_owned(),
            args: optional_single_arg(tail),
        },
        "summon" | "show" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "summon".to_owned(),
            args: optional_single_arg(tail),
        },
        "close" | "hide" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "close".to_owned(),
            args: Vec::new(),
        },
        "refresh" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "refresh".to_owned(),
            args: Vec::new(),
        },
        "pin" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "pin".to_owned(),
            args: vec![required_arg(tail, 0, "id")?],
        },
        "unpin" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "unpin".to_owned(),
            args: vec![required_arg(tail, 0, "id")?],
        },
        "settings" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "settings".to_owned(),
            args: optional_single_arg(tail),
        },
        "status" => Request::Dispatch {
            target: "launcher".to_owned(),
            action: "status".to_owned(),
            args: Vec::new(),
        },
        "ping" => Request::Ping,
        "quit" => Request::Quit,
        other => bail!("unknown omarchy-startmenu command `{other}`"),
    };

    Ok(ParsedIpcInvocation { socket, request })
}

/// Parses `runeshell settings [--socket <path>] [page]` into an IPC dispatch request.
///
/// # Errors
/// Returns an error if `--socket` is missing its path or unexpected extra arguments are passed.
pub fn parse_settings_args(args: &[String]) -> Result<ParsedIpcInvocation> {
    let (socket, rest) = split_leading_socket(args)?;
    let page_args = match rest {
        [] => Vec::new(),
        [page] => vec![page.clone()],
        _ => bail!("settings accepts at most one optional <page> argument"),
    };
    Ok(ParsedIpcInvocation {
        socket,
        request: Request::Dispatch {
            target: "shell".to_owned(),
            action: "settings".to_owned(),
            args: page_args,
        },
    })
}

/// Parses `runeshell picker <theme|background> [--socket <path>] [--filter <query> | --theme <slug>]`
/// into an IPC `shell open-modal` dispatch request.
///
/// # Errors
/// Returns an error if the picker kind is missing/unknown, a flag value is missing, or an
/// unsupported flag is provided.
pub fn parse_picker_args(args: &[String]) -> Result<ParsedIpcInvocation> {
    let (mut socket, rest) = split_leading_socket(args)?;
    let Some((kind, tail)) = rest.split_first() else {
        bail!("missing picker target (expected `theme` or `background`)");
    };

    let (modal_id, is_theme) = match kind.as_str() {
        "theme" => ("omarchy.theme-picker", true),
        "background" | "bg" => ("omarchy.background-picker", false),
        other => bail!("unknown picker `{other}` (expected `theme` or `background`)"),
    };

    let mut payload = serde_json::Map::new();
    let mut i = 0;
    while i < tail.len() {
        match tail[i].as_str() {
            "--socket" => {
                i += 1;
                let Some(path) = tail.get(i) else {
                    bail!("--socket requires a path argument");
                };
                socket = Some(PathBuf::from(path));
            }
            "--filter" if is_theme => {
                i += 1;
                let Some(query) = tail.get(i) else {
                    bail!("--filter requires a query argument");
                };
                payload.insert(
                    "filter".to_owned(),
                    serde_json::Value::String(query.clone()),
                );
            }
            "--theme" if !is_theme => {
                i += 1;
                let Some(slug) = tail.get(i) else {
                    bail!("--theme requires a theme slug argument");
                };
                payload.insert("theme".to_owned(), serde_json::Value::String(slug.clone()));
            }
            other => bail!("unknown picker flag `{other}`"),
        }
        i += 1;
    }

    let payload_json = serde_json::Value::Object(payload).to_string();
    Ok(ParsedIpcInvocation {
        socket,
        request: Request::Dispatch {
            target: "shell".to_owned(),
            action: "open-modal".to_owned(),
            args: vec![modal_id.to_owned(), payload_json],
        },
    })
}

/// Parses `runeshell ipc [--socket <path>] <command> ...` into an IPC [`Request`].
///
/// # Errors
/// Returns an error if required arguments are missing or the command is unknown.
pub fn parse_ipc_args(args: &[String]) -> Result<ParsedIpcInvocation> {
    let (socket, rest) = split_leading_socket(args)?;
    let Some((cmd, tail)) = rest.split_first() else {
        bail!("missing ipc command");
    };

    let request = match cmd.as_str() {
        "ping" => Request::Ping,
        "list" => Request::List,
        "status" => Request::Status,
        "show" => Request::Show {
            id: required_arg(tail, 0, "surface id")?,
        },
        "hide" => Request::Hide {
            id: required_arg(tail, 0, "surface id")?,
        },
        "toggle" => Request::Toggle {
            id: required_arg(tail, 0, "surface id")?,
        },
        "call" => {
            let target = required_arg(tail, 0, "target")?;
            let action = required_arg(tail, 1, "action")?;
            let call_args = tail.get(2..).map_or_else(Vec::new, <[String]>::to_vec);
            Request::Dispatch {
                target,
                action,
                args: call_args,
            }
        }
        "reload" => Request::Reload,
        "quit" => Request::Quit,
        other => bail!("unknown ipc command `{other}`"),
    };

    Ok(ParsedIpcInvocation { socket, request })
}

/// Parses `runeshell debug-lock` CLI flags into a [`DebugLockCommand`].
///
/// Supported flags:
/// `-h`, `--help`, `--width <px>`, `--height <px>`, `--size <WxH>`, `--bullets <N>`,
/// `--error <msg>`, `--authenticating`, `--caps-lock`, `--out <path.png>`,
/// `--theme <id|omarchy>`, `--wallpaper <path>`, `--no-wallpaper`, `--secondary`,
/// `--username <name>`.
///
/// `-h` and `--help` are recognized only in flag position, so values such as `--error -h` or
/// `--username --help` are preserved verbatim.
///
/// # Errors
/// Returns an error if a flag is unknown, missing its value, or has an invalid/out-of-bounds value.
pub fn parse_debug_lock_args(args: &[String]) -> Result<DebugLockCommand> {
    let mut opts = DebugLockOptions::default();
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(DebugLockCommand::Help),
            "--width" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--width requires a pixel value"))?;
                opts.width = parse_debug_lock_dimension(raw, "--width")?;
            }
            "--height" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--height requires a pixel value"))?;
                opts.height = parse_debug_lock_dimension(raw, "--height")?;
            }
            "--size" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--size requires a WxH value (e.g. 1280x720)"))?;
                let (w, h) = parse_debug_lock_size(raw)?;
                opts.width = w;
                opts.height = h;
            }
            "--bullets" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--bullets requires a count argument"))?;
                let count: usize = raw
                    .parse()
                    .map_err(|_| anyhow!("invalid --bullets count `{raw}`"))?;
                if count > MAX_PASSWORD_CHARS {
                    bail!("--bullets count `{count}` exceeds maximum ({MAX_PASSWORD_CHARS})");
                }
                opts.bullets = count;
            }
            "--error" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--error requires a message argument"))?;
                if raw.trim().is_empty() {
                    bail!("--error message must not be empty");
                }
                opts.error = Some(raw.clone());
            }
            "--authenticating" => {
                opts.authenticating = true;
            }
            "--caps-lock" => {
                opts.caps_lock = true;
            }
            "--out" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--out requires a PNG output path"))?;
                if raw.trim().is_empty() {
                    bail!("--out path must not be empty");
                }
                opts.out = Some(PathBuf::from(raw));
            }
            "--theme" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--theme requires a theme id (or `omarchy`)"))?;
                if raw.trim().is_empty() {
                    bail!("--theme id must not be empty");
                }
                opts.theme = if raw == "omarchy" {
                    ThemeSource::OmarchyLive
                } else {
                    ThemeSource::Bundled { id: raw.clone() }
                };
            }
            "--wallpaper" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--wallpaper requires an image file path"))?;
                if raw.trim().is_empty() {
                    bail!("--wallpaper path must not be empty");
                }
                opts.wallpaper = Some(PathBuf::from(raw));
                opts.no_wallpaper = false;
            }
            "--no-wallpaper" => {
                opts.no_wallpaper = true;
                opts.wallpaper = None;
            }
            "--secondary" => {
                opts.secondary = true;
            }
            "--username" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--username requires a non-empty value"))?;
                if raw.trim().is_empty() {
                    bail!("--username must not be empty");
                }
                opts.username = Some(raw.clone());
            }
            other => bail!("unknown debug-lock flag `{other}`"),
        }
        i += 1;
    }

    Ok(DebugLockCommand::Run(opts))
}

fn parse_debug_lock_dimension(raw: &str, flag: &str) -> Result<u32> {
    let px: u32 = raw
        .parse()
        .map_err(|_| anyhow!("invalid {flag} value `{raw}` (expected positive integer)"))?;
    if px == 0 || px > MAX_TARGET_RENDER_DIM {
        bail!("{flag} must be between 1 and {MAX_TARGET_RENDER_DIM} pixels (got {px})");
    }
    Ok(px)
}

fn parse_debug_lock_size(raw: &str) -> Result<(u32, u32)> {
    let mut parts = raw.split(['x', 'X']);
    let Some(w_str) = parts.next() else {
        bail!("invalid --size `{raw}` (expected WxH, e.g. 1280x720)");
    };
    let Some(h_str) = parts.next() else {
        bail!("invalid --size `{raw}` (expected WxH, e.g. 1280x720)");
    };
    if parts.next().is_some() {
        bail!("invalid --size `{raw}` (expected WxH, e.g. 1280x720)");
    }
    let w = parse_debug_lock_dimension(w_str, "--size width")?;
    let h = parse_debug_lock_dimension(h_str, "--size height")?;
    Ok((w, h))
}

/// Discovers the bundled `.luau` extensions directory using standard precedence:
/// 1. `RUNESHELL_EXTENSIONS_DIR` environment variable
/// 2. `<exe_dir>/../share/runeshell/extensions`
/// 3. `./extensions`
/// 4. `<exe_dir>/../../extensions` (cargo `target/{debug,release}/runeshell` dev layout)
#[must_use]
pub fn discover_bundled_extensions_dir() -> Option<PathBuf> {
    let env_override = env::var("RUNESHELL_EXTENSIONS_DIR").ok();
    let exe_path = env::current_exe().ok();
    let cwd = env::current_dir().ok();
    discover_bundled_extensions_dir_with(
        env_override.as_deref(),
        exe_path.as_deref(),
        cwd.as_deref(),
    )
}

/// Deterministic helper backing [`discover_bundled_extensions_dir`] for headless tests.
#[must_use]
pub fn discover_bundled_extensions_dir_with(
    env_override: Option<&str>,
    exe_path: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }

    if let Some(exe_dir) = exe_path.and_then(Path::parent) {
        let installed = exe_dir.join("../share/runeshell/extensions");
        if installed.is_dir() {
            return Some(installed);
        }
    }

    if let Some(dir) = cwd {
        let local = dir.join("extensions");
        if local.is_dir() {
            return Some(local);
        }
    }

    if let Some(exe_dir) = exe_path.and_then(Path::parent) {
        let dev_checkout = exe_dir.join("../../extensions");
        if dev_checkout.is_dir() {
            return Some(dev_checkout);
        }
    }

    None
}

/// Returns the user-override `.luau` extensions directory (`~/.config/runeshell/extensions`).
#[must_use]
pub fn discover_user_extensions_dir() -> PathBuf {
    runeshell_config_dir().join("extensions")
}

fn split_leading_socket(args: &[String]) -> Result<(Option<PathBuf>, &[String])> {
    if let Some(first) = args.first()
        && first == "--socket"
    {
        let Some(path) = args.get(1) else {
            bail!("--socket requires a path argument");
        };
        return Ok((Some(PathBuf::from(path)), &args[2..]));
    }
    Ok((None, args))
}

fn optional_single_arg(tail: &[String]) -> Vec<String> {
    tail.first().cloned().into_iter().collect()
}

fn required_arg(args: &[String], index: usize, name: &str) -> Result<String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| anyhow!("missing required <{name}> argument"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parse_picker_args_handles_theme_background_flags_and_socket_positions() {
        let theme_plain = parse_picker_args(&s(&["theme"])).expect("theme plain");
        assert_eq!(theme_plain.socket, None);
        assert_eq!(
            theme_plain.request,
            Request::Dispatch {
                target: "shell".to_owned(),
                action: "open-modal".to_owned(),
                args: vec!["omarchy.theme-picker".to_owned(), "{}".to_owned()],
            }
        );

        let theme_filtered =
            parse_picker_args(&s(&["theme", "--filter", "nord"])).expect("theme --filter");
        assert_eq!(theme_filtered.socket, None);
        assert_eq!(
            theme_filtered.request,
            Request::Dispatch {
                target: "shell".to_owned(),
                action: "open-modal".to_owned(),
                args: vec![
                    "omarchy.theme-picker".to_owned(),
                    r#"{"filter":"nord"}"#.to_owned(),
                ],
            }
        );

        let bg_plain = parse_picker_args(&s(&["background"])).expect("background plain");
        assert_eq!(
            bg_plain.request,
            Request::Dispatch {
                target: "shell".to_owned(),
                action: "open-modal".to_owned(),
                args: vec!["omarchy.background-picker".to_owned(), "{}".to_owned()],
            }
        );

        let bg_alias_theme =
            parse_picker_args(&s(&["bg", "--theme", "tokyo-night"])).expect("bg --theme");
        assert_eq!(
            bg_alias_theme.request,
            Request::Dispatch {
                target: "shell".to_owned(),
                action: "open-modal".to_owned(),
                args: vec![
                    "omarchy.background-picker".to_owned(),
                    r#"{"theme":"tokyo-night"}"#.to_owned(),
                ],
            }
        );

        let leading_socket =
            parse_picker_args(&s(&["--socket", "/tmp/a.sock", "theme", "--filter", "cat"]))
                .expect("leading --socket");
        assert_eq!(leading_socket.socket, Some(PathBuf::from("/tmp/a.sock")));
        assert_eq!(
            leading_socket.request,
            Request::Dispatch {
                target: "shell".to_owned(),
                action: "open-modal".to_owned(),
                args: vec![
                    "omarchy.theme-picker".to_owned(),
                    r#"{"filter":"cat"}"#.to_owned(),
                ],
            }
        );

        let trailing_socket = parse_picker_args(&s(&[
            "bg",
            "--theme",
            "everforest",
            "--socket",
            "/tmp/b.sock",
        ]))
        .expect("trailing --socket");
        assert_eq!(trailing_socket.socket, Some(PathBuf::from("/tmp/b.sock")));
        assert_eq!(
            trailing_socket.request,
            Request::Dispatch {
                target: "shell".to_owned(),
                action: "open-modal".to_owned(),
                args: vec![
                    "omarchy.background-picker".to_owned(),
                    r#"{"theme":"everforest"}"#.to_owned(),
                ],
            }
        );

        let middle_socket = parse_picker_args(&s(&[
            "background",
            "--socket",
            "/tmp/c.sock",
            "--theme",
            "gruvbox",
        ]))
        .expect("middle --socket");
        assert_eq!(middle_socket.socket, Some(PathBuf::from("/tmp/c.sock")));
    }

    #[test]
    fn parse_picker_args_rejects_invalid_targets_flags_and_missing_values() {
        assert!(parse_picker_args(&s(&[])).is_err());
        assert!(parse_picker_args(&s(&["wallpaper"])).is_err());
        assert!(parse_picker_args(&s(&["--socket"])).is_err());
        assert!(parse_picker_args(&s(&["--socket", "/tmp/a.sock"])).is_err());
        assert!(parse_picker_args(&s(&["theme", "--socket"])).is_err());
        assert!(parse_picker_args(&s(&["theme", "--filter"])).is_err());
        assert!(parse_picker_args(&s(&["bg", "--theme"])).is_err());
        // Cross-target flags and unknown flags must fail cleanly.
        assert!(parse_picker_args(&s(&["theme", "--theme", "nord"])).is_err());
        assert!(parse_picker_args(&s(&["background", "--filter", "nord"])).is_err());
        assert!(parse_picker_args(&s(&["theme", "--bogus"])).is_err());
    }

    #[test]
    fn parse_debug_lock_args_defaults_and_full_flags() {
        let DebugLockCommand::Run(defaults) =
            parse_debug_lock_args(&s(&[])).expect("default debug-lock args")
        else {
            panic!("expected DebugLockCommand::Run for empty args");
        };
        assert_eq!(defaults, DebugLockOptions::default());
        assert_eq!(defaults.width, DEFAULT_DEBUG_LOCK_WIDTH);
        assert_eq!(defaults.height, DEFAULT_DEBUG_LOCK_HEIGHT);
        assert_eq!(defaults.bullets, 0);
        assert_eq!(defaults.error, None);
        assert!(!defaults.authenticating);
        assert!(!defaults.caps_lock);
        assert_eq!(defaults.out, None);
        assert_eq!(defaults.theme, ThemeSource::OmarchyLive);
        assert_eq!(defaults.wallpaper, None);
        assert!(!defaults.no_wallpaper);
        assert!(!defaults.secondary);
        assert_eq!(defaults.username, None);

        let DebugLockCommand::Run(full) = parse_debug_lock_args(&s(&[
            "--size",
            "1920x1080",
            "--bullets",
            "8",
            "--error",
            "Authentication failed",
            "--authenticating",
            "--caps-lock",
            "--out",
            "/tmp/lock-preview.png",
            "--theme",
            "tokyo-night",
            "--wallpaper",
            "/tmp/bg.png",
            "--secondary",
            "--username",
            "alice",
        ]))
        .expect("full debug-lock args") else {
            panic!("expected DebugLockCommand::Run for full args");
        };
        assert_eq!(full.width, 1920);
        assert_eq!(full.height, 1080);
        assert_eq!(full.bullets, 8);
        assert_eq!(full.error.as_deref(), Some("Authentication failed"));
        assert!(full.authenticating);
        assert!(full.caps_lock);
        assert_eq!(full.out, Some(PathBuf::from("/tmp/lock-preview.png")));
        assert_eq!(
            full.theme,
            ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            }
        );
        assert_eq!(full.wallpaper, Some(PathBuf::from("/tmp/bg.png")));
        assert!(!full.no_wallpaper);
        assert!(full.secondary);
        assert_eq!(full.username.as_deref(), Some("alice"));

        let DebugLockCommand::Run(explicit_dims) = parse_debug_lock_args(&s(&[
            "--size",
            "1600X900",
            "--width",
            "1440",
            "--height",
            "810",
            "--theme",
            "omarchy",
            "--no-wallpaper",
        ]))
        .expect("explicit width/height overrides --size") else {
            panic!("expected DebugLockCommand::Run for explicit dims");
        };
        assert_eq!(explicit_dims.width, 1440);
        assert_eq!(explicit_dims.height, 810);
        assert_eq!(explicit_dims.theme, ThemeSource::OmarchyLive);
        assert!(explicit_dims.no_wallpaper);
        assert_eq!(explicit_dims.wallpaper, None);
    }

    #[test]
    fn parse_debug_lock_args_recognizes_help_only_in_flag_position() {
        assert_eq!(
            parse_debug_lock_args(&s(&["-h"])).expect("-h"),
            DebugLockCommand::Help
        );
        assert_eq!(
            parse_debug_lock_args(&s(&["--help"])).expect("--help"),
            DebugLockCommand::Help
        );
        assert_eq!(
            parse_debug_lock_args(&s(&["--size", "640x360", "--help"])).expect("trailing --help"),
            DebugLockCommand::Help
        );

        let DebugLockCommand::Run(opts) =
            parse_debug_lock_args(&s(&["--error", "-h", "--username", "--help"]))
                .expect("flag values matching -h / --help must be preserved")
        else {
            panic!("expected DebugLockCommand::Run when -h/--help are flag values");
        };
        assert_eq!(opts.error.as_deref(), Some("-h"));
        assert_eq!(opts.username.as_deref(), Some("--help"));
    }

    #[test]
    fn parse_debug_lock_args_rejects_invalid_flags_and_bounds() {
        let too_large = (MAX_TARGET_RENDER_DIM + 1).to_string();
        let too_many_bullets = (MAX_PASSWORD_CHARS + 1).to_string();
        let bad_cases = [
            s(&["--width"]),
            s(&["--width", "0"]),
            s(&["--width", "abc"]),
            s(&["--width", &too_large]),
            s(&["--height"]),
            s(&["--height", "0"]),
            s(&["--height", "-10"]),
            s(&["--height", &too_large]),
            s(&["--size"]),
            s(&["--size", "1280"]),
            s(&["--size", "1280x"]),
            s(&["--size", "x720"]),
            s(&["--size", "0x720"]),
            s(&["--size", "1280x0"]),
            s(&["--size", "1280x720x2"]),
            s(&["--size", &format!("{too_large}x720")]),
            s(&["--bullets"]),
            s(&["--bullets", "-1"]),
            s(&["--bullets", "abc"]),
            s(&["--bullets", &too_many_bullets]),
            s(&["--error"]),
            s(&["--error", "   "]),
            s(&["--out"]),
            s(&["--out", ""]),
            s(&["--theme"]),
            s(&["--theme", ""]),
            s(&["--wallpaper"]),
            s(&["--wallpaper", ""]),
            s(&["--username"]),
            s(&["--username", "  "]),
            s(&["--bogus"]),
            s(&["positional"]),
        ];

        for case in &bad_cases {
            assert!(
                parse_debug_lock_args(case).is_err(),
                "expected error for invalid debug-lock args: {case:?}"
            );
        }
    }
}
