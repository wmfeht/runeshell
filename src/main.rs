//! Unified CLI, `omarchy-startmenu` multi-call shim, and Wayland desktop shell daemon entrypoint
//! for `runeshell`.

use std::env;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use runeshell::cli::{
    DebugLockCommand, ParsedIpcInvocation, discover_bundled_extensions_dir,
    discover_user_extensions_dir, is_startmenu_shim_argv0, parse_debug_lock_args, parse_ipc_args,
    parse_picker_args, parse_settings_args, parse_startmenu_shim_args,
};
use runeshell::debug_lock::run_debug_lock;
use runeshell_components::{
    ExtensionActionSink, LuauActionSink, LuauHudSurface, LuauModalSurface, LuauPanelSurface,
    LuauStatusBar, NotificationToastSurface, QuickPanel,
};
use runeshell_core::{
    ActiveModalState, BarAnchorRegistry, DisplayCutouts, PopupCoordinator, RealHostBridge,
    ShellHost, ShellPrefs,
};
use runeshell_ipc::{Response, default_socket_path, send_request};
use runeshell_luau::ExtensionManager;
use runeshell_services::{ServiceHub, ThemeSource};
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    init_tracing();

    let mut raw_args = env::args();
    let argv0 = raw_args.next().unwrap_or_else(|| "runeshell".to_owned());
    let args: Vec<String> = raw_args.collect();

    if is_startmenu_shim_argv0(&argv0) {
        return run_startmenu_shim(&args);
    }

    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return Ok(());
    }

    match args[0].as_str() {
        "daemon" => run_daemon(&args[1..]),
        "preview" => run_preview(&args[1..]),
        "debug-lock" => run_debug_lock_cmd(&args[1..]),
        "settings" => run_settings(&args[1..]),
        "picker" => run_picker(&args[1..]),
        "ipc" => run_ipc(&args[1..]),
        other => {
            print_usage();
            bail!("unknown subcommand `{other}`");
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "runeshell=info,runeshell_core=info,runeshell_services=info,runeshell_luau=info",
        )
    });
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

struct LaunchFlags {
    socket: Option<PathBuf>,
    floating: bool,
    theme: ThemeSource,
    extensions_dir: Option<PathBuf>,
}

fn parse_launch_flags(args: &[String]) -> Result<LaunchFlags> {
    let mut socket = None;
    let mut floating = false;
    let mut theme = ThemeSource::OmarchyLive;
    let mut extensions_dir = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--socket" => {
                i += 1;
                let Some(path) = args.get(i) else {
                    bail!("--socket requires a path argument");
                };
                socket = Some(PathBuf::from(path));
            }
            "--floating" => floating = true,
            "--theme" => {
                i += 1;
                let Some(id) = args.get(i) else {
                    bail!("--theme requires a theme id (or `omarchy`)");
                };
                theme = if id == "omarchy" {
                    ThemeSource::OmarchyLive
                } else {
                    ThemeSource::Bundled { id: id.clone() }
                };
            }
            "--extensions-dir" => {
                i += 1;
                let Some(path) = args.get(i) else {
                    bail!("--extensions-dir requires a directory path");
                };
                extensions_dir = Some(PathBuf::from(path));
            }
            other => bail!("unknown flag `{other}`"),
        }
        i += 1;
    }

    Ok(LaunchFlags {
        socket,
        floating,
        theme,
        extensions_dir,
    })
}

fn build_shell_host(
    flags: &LaunchFlags,
    demo_if_disconnected: bool,
    multi_monitor_bars: bool,
) -> ShellHost {
    let hub = ServiceHub::new(flags.theme.clone(), demo_if_disconnected);
    let bridge = Arc::new(RealHostBridge::new(hub.clone()));

    let bundled_dir = flags
        .extensions_dir
        .clone()
        .or_else(discover_bundled_extensions_dir);
    let user_dir = discover_user_extensions_dir();

    let extensions = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn runeshell_luau::HostBridge>,
        bundled_dir.clone(),
        Some(user_dir.clone()),
    )));
    bridge.attach_extensions(Arc::downgrade(&extensions));

    {
        let mut mgr = extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let load_errors = mgr.discover_and_load();
        let total = mgr.list_extensions().len();
        tracing::info!(
            loaded = total,
            errors = load_errors.len(),
            bundled = ?bundled_dir,
            user = %user_dir.display(),
            "initialized Luau extension runtime"
        );
        for err in &load_errors {
            tracing::warn!(error = %err, "Luau extension load issue (isolated)");
        }
    }

    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let active_modal: ActiveModalState = Arc::new(Mutex::new(None));
    let bar_anchors = Arc::new(BarAnchorRegistry::new());
    let cutouts = DisplayCutouts::load_default();
    let sink: Arc<dyn LuauActionSink> = Arc::new(
        ExtensionActionSink::new(Arc::clone(&extensions)).with_after_action({
            let redraw_bridge = Arc::clone(&bridge);
            move |_, _| redraw_bridge.request_redraw()
        }),
    );
    let image_cache = runeshell_components::luau_renderer::create_image_cache({
        let redraw_bridge = Arc::clone(&bridge);
        move || redraw_bridge.request_redraw()
    });

    let notif_service = hub.notifications().clone();
    let mut host = ShellHost::new(hub)
        .with_prefs(ShellPrefs {
            floating_bar: flags.floating,
        })
        .with_embedded_launcher(true)
        .with_extension_manager(Arc::clone(&extensions))
        .with_luau_bridge(bridge)
        .with_popup_coordinator(Arc::clone(&popups))
        .with_active_modal(Arc::clone(&active_modal))
        .with_bar_anchors(Arc::clone(&bar_anchors))
        .with_cutouts(cutouts.clone());

    let bar_tooltip_sync = host.tooltip_sync_callback(false);
    let panel_tooltip_sync = host.tooltip_sync_callback(true);
    let modal_tooltip_sync = host.tooltip_sync_callback(true);

    if multi_monitor_bars {
        let bar_extensions = Arc::clone(&extensions);
        let bar_sink = Arc::clone(&sink);
        let bar_cutouts = cutouts;
        let factory_anchors = Arc::clone(&bar_anchors);
        let bar_image_cache = Arc::clone(&image_cache);
        host = host.with_bar_factory(move |_output| {
            let sync = Arc::clone(&bar_tooltip_sync);
            Box::new(
                LuauStatusBar::new(Arc::clone(&bar_extensions), Arc::clone(&bar_sink))
                    .with_cutouts(bar_cutouts.clone())
                    .with_bar_anchors(Arc::clone(&factory_anchors))
                    .with_image_cache(Arc::clone(&bar_image_cache))
                    .with_monitor_tooltip_sync(move |mon_gid, updates| sync(mon_gid, updates)),
            )
        });
    } else {
        let sync = Arc::clone(&bar_tooltip_sync);
        host = host.register(
            LuauStatusBar::new(Arc::clone(&extensions), Arc::clone(&sink))
                .with_cutouts(cutouts)
                .with_bar_anchors(bar_anchors)
                .with_image_cache(Arc::clone(&image_cache))
                .with_monitor_tooltip_sync(move |mon_gid, updates| sync(mon_gid, updates)),
        );
    }

    host.register(
        LuauPanelSurface::new(Arc::clone(&extensions), Arc::clone(&sink), popups)
            .with_image_cache(Arc::clone(&image_cache))
            .with_monitor_tooltip_sync(move |mon_gid, updates| {
                panel_tooltip_sync(mon_gid, updates);
            }),
    )
    .register(
        LuauModalSurface::new(Arc::clone(&extensions), Arc::clone(&sink), active_modal)
            .with_image_cache(Arc::clone(&image_cache))
            .with_monitor_tooltip_sync(move |mon_gid, updates| {
                modal_tooltip_sync(mon_gid, updates);
            }),
    )
    .register(LuauHudSurface::new(extensions, sink).with_image_cache(Arc::clone(&image_cache)))
    .register_with_dispatcher(move |dispatcher| {
        NotificationToastSurface::with_service(notif_service, dispatcher)
            .with_image_cache(image_cache)
    })
    .register(QuickPanel::new())
}

fn run_daemon(args: &[String]) -> Result<()> {
    let flags = parse_launch_flags(args)?;
    let host = build_shell_host(&flags, false, true);
    host.run_daemon(flags.socket)
}

fn run_preview(args: &[String]) -> Result<()> {
    let flags = parse_launch_flags(args)?;
    let host = build_shell_host(&flags, true, false);
    host.run_preview()
}

fn run_debug_lock_cmd(args: &[String]) -> Result<()> {
    match parse_debug_lock_args(args)? {
        DebugLockCommand::Help => {
            print_debug_lock_usage();
            Ok(())
        }
        DebugLockCommand::Run(opts) => run_debug_lock(opts),
    }
}

fn run_settings(args: &[String]) -> Result<()> {
    let invocation = parse_settings_args(args)?;
    dispatch_ipc(invocation)
}

fn run_picker(args: &[String]) -> Result<()> {
    let invocation = parse_picker_args(args)?;
    dispatch_ipc(invocation)
}

fn run_ipc(args: &[String]) -> Result<()> {
    let invocation = parse_ipc_args(args)?;
    dispatch_ipc(invocation)
}

fn run_startmenu_shim(args: &[String]) -> Result<()> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_startmenu_shim_usage();
        return Ok(());
    }
    let invocation = parse_startmenu_shim_args(args)?;
    dispatch_ipc(invocation)
}

fn dispatch_ipc(invocation: ParsedIpcInvocation) -> Result<()> {
    let path = invocation.socket.unwrap_or_else(default_socket_path);
    let reply = send_request(&path, &invocation.request)?;
    match reply {
        Response::Ok { message, data } => {
            if let Some(json) = data {
                println!("{}", serde_json::to_string_pretty(&json)?);
            } else if let Some(msg) = message {
                println!("{msg}");
            }
            Ok(())
        }
        Response::Err { message } => bail!("daemon error: {message}"),
    }
}

fn print_usage() {
    eprintln!(
        "\
runeshell — Unified Rune + Luau Wayland desktop shell

USAGE:
  runeshell daemon [--socket <path>] [--floating] [--theme <id|omarchy>] [--extensions-dir <path>]
  runeshell preview [--floating] [--theme <id|omarchy>] [--extensions-dir <path>]
  runeshell debug-lock [--size <WxH> | --width <px> --height <px>] [--bullets <N>]
                       [--error <msg>] [--authenticating] [--caps-lock]
                       [--theme <id|omarchy>] [--wallpaper <path> | --no-wallpaper]
                       [--secondary] [--username <name>] [--out <path.png>]
  runeshell settings [--socket <path>] [page]
  runeshell picker theme [--socket <path>] [--filter <query>]
  runeshell picker background [--socket <path>] [--theme <slug>]
  runeshell ipc [--socket <path>] <command>

IPC COMMANDS:
  ping                              Check daemon health
  list                              List registered shell surfaces
  status                            Print JSON snapshot of Hyprland, theme, and surfaces
  show <surface-id>                 Show a shell surface (e.g. launcher, quick-panel)
  hide <surface-id>                 Hide a shell surface
  toggle <surface-id>               Toggle a shell surface
  call <target> <action> [args...]  Invoke a shell, launcher, component, or .luau extension IPC target
  reload                            Reload live theme, config, and Hyprland state
  quit                              Shut down the shell daemon"
    );
}

fn print_debug_lock_usage() {
    eprintln!(
        "\
runeshell debug-lock — Preview the native lock screen safely without locking the desktop

USAGE:
  runeshell debug-lock [OPTIONS]

OPTIONS:
  --width <px>          Preview width in pixels (default: 1280)
  --height <px>         Preview height in pixels (default: 720)
  --size <WxH>          Preview dimensions (e.g. 1920x1080)
  --bullets <N>         Initial masked password bullet count (0..=256)
  --error <msg>         Initial error banner text (e.g. \"Authentication failed\")
  --authenticating      Start in the verifying/authenticating state
  --caps-lock           Start with the Caps Lock indicator active
  --theme <id|omarchy>  Theme source (default: omarchy)
  --wallpaper <path>    Override wallpaper image path
  --no-wallpaper        Force theme gradient backdrop without wallpaper
  --secondary           Preview secondary monitor clock-only layout
  --username <name>     Override displayed username
  --out <path.png>      Headless PNG export mode (renders one frame and exits)

INTERACTIVE HOTKEYS:
  Type / Backspace      Add or remove password bullets
  Ctrl+U                Clear entered bullets and error banner
  Enter                 Run 600ms mock auth (type \"unlock\" for mock unlock toast)
  F1                    Toggle authenticating state
  F2                    Toggle mock error message (\"Authentication failed\")
  F3                    Toggle Caps Lock indicator
  F4                    Toggle bottom debug hint overlay
  Esc / Ctrl+Q          Close preview window"
    );
}

fn print_startmenu_shim_usage() {
    eprintln!(
        "\
omarchy-startmenu (runeshell multi-call shim)

USAGE:
  omarchy-startmenu [--socket <path>] <command>

COMMANDS:
  toggle [route]     Toggle the embedded Start Menu (default route: root)
  summon [route]     Show the embedded Start Menu on route
  close              Hide the embedded Start Menu
  refresh            Reload launcher apps, menus, and live theme
  pin <id>           Pin an app or menu entry
  unpin <id>         Unpin an app or menu entry
  settings [page]    Open the Unified Shell Settings window
  status             Print embedded launcher visibility JSON
  ping               Check runeshell daemon health
  quit               Shut down the runeshell daemon"
    );
}
