//! CLI and daemon entrypoint for `runeshell` — a prototype Rune-based Wayland desktop shell.

use std::env;
use std::path::PathBuf;

use anyhow::{Result, bail};
use runeshell_components::{QuickPanel, StatusBar};
use runeshell_core::{ShellHost, ShellPrefs};
use runeshell_ipc::{Request, Response, default_socket_path, send_request};
use runeshell_services::{ServiceHub, ThemeSource};
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    init_tracing();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return Ok(());
    }

    match args[0].as_str() {
        "daemon" => run_daemon(&args[1..]),
        "preview" => run_preview(&args[1..]),
        "ipc" => run_ipc(&args[1..]),
        other => {
            print_usage();
            bail!("unknown subcommand `{other}`");
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("runeshell=info,runeshell_core=info,runeshell_services=info")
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
}

fn parse_launch_flags(args: &[String]) -> Result<LaunchFlags> {
    let mut socket = None;
    let mut floating = false;
    let mut theme = ThemeSource::OmarchyLive;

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
            other => bail!("unknown flag `{other}`"),
        }
        i += 1;
    }

    Ok(LaunchFlags {
        socket,
        floating,
        theme,
    })
}

fn build_shell_host(flags: &LaunchFlags, demo_if_disconnected: bool) -> ShellHost {
    let hub = ServiceHub::new(flags.theme.clone(), demo_if_disconnected);
    ShellHost::new(hub)
        .with_prefs(ShellPrefs {
            floating_bar: flags.floating,
        })
        .register(StatusBar::new())
        .register(QuickPanel::new())
}

fn run_daemon(args: &[String]) -> Result<()> {
    let flags = parse_launch_flags(args)?;
    let host = build_shell_host(&flags, false);
    host.run_daemon(flags.socket)
}

fn run_preview(args: &[String]) -> Result<()> {
    let flags = parse_launch_flags(args)?;
    let host = build_shell_host(&flags, true);
    host.run_preview()
}

fn run_ipc(args: &[String]) -> Result<()> {
    let mut socket: Option<PathBuf> = None;
    let mut rest = args;
    if let Some(first) = rest.first()
        && first == "--socket"
    {
        let Some(path) = rest.get(1) else {
            bail!("--socket requires a path argument");
        };
        socket = Some(PathBuf::from(path));
        rest = &rest[2..];
    }

    let Some((cmd, tail)) = rest.split_first() else {
        print_usage();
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

    let path = socket.unwrap_or_else(default_socket_path);
    let reply = send_request(&path, &request)?;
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

fn required_arg(args: &[String], index: usize, name: &str) -> Result<String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("missing required <{name}> argument"))
}

fn print_usage() {
    eprintln!(
        "\
runeshell — Rune-based Wayland desktop shell prototype

USAGE:
  runeshell daemon [--socket <path>] [--floating] [--theme <id|omarchy>]
  runeshell preview [--floating] [--theme <id|omarchy>]
  runeshell ipc [--socket <path>] <command>

IPC COMMANDS:
  ping                              Check daemon health
  list                              List registered shell surfaces
  status                            Print JSON snapshot of Hyprland, theme, and surfaces
  show <surface-id>                 Show a shell surface (e.g. quick-panel)
  hide <surface-id>                 Hide a shell surface
  toggle <surface-id>               Toggle a shell surface
  call <target> <action> [args...]  Invoke a component or `shell` IPC action
  reload                            Reload live theme & Hyprland state
  quit                              Shut down the shell daemon"
    );
}
