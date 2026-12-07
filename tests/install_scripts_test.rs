//! Isolated integration tests for `scripts/install-local.sh` and `scripts/uninstall-local.sh`.
//!
//! Every test runs strictly inside a fresh [`tempfile::TempDir`] with overridden `HOME`,
//! `BIN_DIR`, `XDG_*`, `OMARCHY_PATH`, and a completely hermetic `PATH` containing only
//! whitelisted coreutils/`jq` symlinks plus recording stub scripts for `systemctl`, `hyprctl`,
//! `omarchy-restart-shell`, `omarchy-launch-shell`, `omarchy-shell`, `pkill`, and `quickshell` so
//! the host desktop session and user home directory are never touched.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directory");
    }
    fs::write(path, content).expect("write executable file");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .expect("set executable permissions");
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directory");
    }
    fs::write(path, content).expect("write file");
}

fn file_mode(path: &Path) -> u32 {
    fs::metadata(path)
        .expect("read file metadata")
        .permissions()
        .mode()
        & 0o777
}

/// Captures a deterministic snapshot of every path under `root` (relative path -> kind/content)
/// so `--dry-run` and pre-flight failure tests can prove zero filesystem mutations occurred.
fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .expect("read dir for snapshot")
            .map(|e| e.expect("dir entry"))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("strip snapshot prefix")
                .to_path_buf();
            let meta = fs::symlink_metadata(&path).expect("symlink_metadata");
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).expect("read_link");
                out.insert(rel, format!("symlink:{}", target.display()));
            } else if meta.is_dir() {
                out.insert(rel, "dir".to_owned());
                walk(base, &path, out);
            } else {
                let bytes = fs::read(&path).expect("read file bytes");
                out.insert(rel, format!("file:{}", String::from_utf8_lossy(&bytes)));
            }
        }
    }

    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

struct TestSandbox {
    _temp: TempDir,
    home: PathBuf,
    bin_dir: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    state_home: PathBuf,
    omarchy_path: PathBuf,
    fake_bin: PathBuf,
    dummy_binary: PathBuf,
    log_file: PathBuf,
    hypr_errors_file: PathBuf,
}

impl TestSandbox {
    fn new() -> Self {
        Self::with_dir_names("local-bin", "data")
    }

    fn with_dir_names(bin_dir_name: &str, data_dir_name: &str) -> Self {
        let temp = tempfile::tempdir().expect("create isolated tempdir");
        let root = temp.path();

        let home = root.join("home");
        let bin_dir = root.join(bin_dir_name);
        let config_home = root.join("config");
        let data_home = root.join(data_dir_name);
        let state_home = root.join("state");
        let omarchy_path = root.join("omarchy-share");
        let fake_bin = root.join("fake-bin");
        let dummy_binary = root.join("artifacts/runeshell-dummy");
        let log_file = root.join("invocations.log");
        let hypr_errors_file = root.join("hypr-configerrors.txt");

        for dir in [
            &home,
            &bin_dir,
            &config_home,
            &data_home,
            &state_home,
            &omarchy_path,
            &fake_bin,
        ] {
            fs::create_dir_all(dir).expect("create sandbox dir");
        }

        write_executable(
            &dummy_binary,
            "#!/usr/bin/env bash\necho \"dummy runeshell binary\"\n",
        );

        let sandbox = Self {
            _temp: temp,
            home,
            bin_dir,
            config_home,
            data_home,
            state_home,
            omarchy_path,
            fake_bin,
            dummy_binary,
            log_file,
            hypr_errors_file,
        };
        sandbox.install_hermetic_coreutils();
        sandbox.install_default_stubs();
        sandbox
    }

    /// Symlinks only the explicit POSIX/coreutils + `jq` utilities into `fake_bin` so tests run
    /// with a completely hermetic `PATH` that can never fall through to host `/usr/bin/systemctl`,
    /// `/usr/bin/hyprctl`, `/usr/bin/omarchy-restart-shell`, `/usr/bin/omarchy-launch-shell`,
    /// `/usr/bin/omarchy-shell`, `/usr/bin/pkill`, or `/usr/bin/quickshell`.
    fn install_hermetic_coreutils(&self) {
        const ALLOWED_TOOLS: &[&str] = &[
            "awk", "bash", "cat", "chmod", "cmp", "cp", "dirname", "grep", "install", "jq", "ln",
            "md5sum", "mktemp", "mv", "rm", "sleep", "socat", "touch",
        ];

        for tool in ALLOWED_TOOLS {
            let source = [
                PathBuf::from("/usr/bin").join(tool),
                PathBuf::from("/bin").join(tool),
            ]
            .into_iter()
            .find(|p| p.exists())
            .unwrap_or_else(|| {
                panic!("required host utility `{tool}` not found in /usr/bin or /bin")
            });

            std::os::unix::fs::symlink(&source, self.fake_bin.join(tool))
                .unwrap_or_else(|e| panic!("symlink `{tool}` into hermetic PATH failed: {e}"));
        }
    }

    fn install_default_stubs(&self) {
        let log = self.log_file.display();
        let hypr_err = self.hypr_errors_file.display();

        write_executable(
            &self.fake_bin.join("systemctl"),
            &format!("#!/usr/bin/env bash\nprintf 'systemctl %s\\n' \"$*\" >> '{log}'\nexit 0\n"),
        );

        write_executable(
            &self.fake_bin.join("hyprctl"),
            &format!(
                "#!/usr/bin/env bash\n\
                 printf 'hyprctl %s\\n' \"$*\" >> '{log}'\n\
                 if [[ \"${{1:-}}\" == \"configerrors\" && -f '{hypr_err}' ]]; then\n\
                   cat '{hypr_err}'\n\
                 fi\n\
                 exit 0\n"
            ),
        );

        write_executable(
            &self.fake_bin.join("omarchy-restart-shell"),
            &format!(
                "#!/usr/bin/env bash\nprintf 'omarchy-restart-shell %s\\n' \"$*\" >> '{log}'\nexit 0\n"
            ),
        );

        write_executable(
            &self.fake_bin.join("omarchy-launch-shell"),
            &format!(
                "#!/usr/bin/env bash\nprintf 'omarchy-launch-shell %s\\n' \"$*\" >> '{log}'\nexit 0\n"
            ),
        );

        write_executable(
            &self.fake_bin.join("omarchy-shell"),
            &format!(
                "#!/usr/bin/env bash\nprintf 'omarchy-shell %s\\n' \"$*\" >> '{log}'\nexit 0\n"
            ),
        );

        write_executable(
            &self.fake_bin.join("pkill"),
            &format!("#!/usr/bin/env bash\nprintf 'pkill %s\\n' \"$*\" >> '{log}'\nexit 0\n"),
        );

        write_executable(
            &self.fake_bin.join("pgrep"),
            &format!("#!/usr/bin/env bash\nprintf 'pgrep %s\\n' \"$*\" >> '{log}'\nexit 1\n"),
        );

        write_executable(
            &self.fake_bin.join("quickshell"),
            &format!(
                "#!/usr/bin/env bash\n\
                 printf 'quickshell %s\\n' \"$*\" >> '{log}'\n\
                 if [[ \"${{1:-}}\" == \"list\" ]]; then\n\
                   printf '[]\\n'\n\
                 fi\n\
                 exit 0\n"
            ),
        );
    }

    fn clear_log(&self) {
        if self.log_file.exists() {
            fs::remove_file(&self.log_file).expect("clear stub log");
        }
    }

    fn invocations(&self) -> Vec<String> {
        if !self.log_file.exists() {
            return Vec::new();
        }
        fs::read_to_string(&self.log_file)
            .expect("read stub log")
            .lines()
            .map(|line| line.trim_end().to_owned())
            .collect()
    }

    fn run_script(&self, script_name: &str, args: &[&str], hypr_sig: Option<&str>) -> Output {
        self.run_script_with_bin_in_path(script_name, args, hypr_sig, false)
    }

    fn run_script_with_bin_in_path(
        &self,
        script_name: &str,
        args: &[&str],
        hypr_sig: Option<&str>,
        include_bin_dir_first: bool,
    ) -> Output {
        self.run_script_with_env(script_name, args, hypr_sig, include_bin_dir_first, &[])
    }

    fn run_script_with_env(
        &self,
        script_name: &str,
        args: &[&str],
        hypr_sig: Option<&str>,
        include_bin_dir_first: bool,
        extra_env: &[(&str, &str)],
    ) -> Output {
        let script = repo_root().join("scripts").join(script_name);
        let isolated_path = if include_bin_dir_first {
            format!("{}:{}", self.bin_dir.display(), self.fake_bin.display())
        } else {
            self.fake_bin.display().to_string()
        };

        let mut cmd = Command::new("/usr/bin/env");
        cmd.arg("bash")
            .arg(&script)
            .args(args)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("RUNESHELL_SOCKET")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .env("PATH", isolated_path)
            .env("HOME", &self.home)
            .env("BIN_DIR", &self.bin_dir)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("XDG_STATE_HOME", &self.state_home)
            .env("OMARCHY_PATH", &self.omarchy_path);

        if let Some(sig) = hypr_sig {
            cmd.env("HYPRLAND_INSTANCE_SIGNATURE", sig);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        cmd.output().expect("execute install/uninstall script")
    }

    fn run_installed_shim(&self, shim_name: &str) -> Output {
        let shim_path = self.bin_dir.join(shim_name);
        Command::new(&shim_path)
            .env("PATH", self.fake_bin.display().to_string())
            .env("HOME", &self.home)
            .output()
            .expect("execute installed shim")
    }

    fn shell_json_path(&self) -> PathBuf {
        self.config_home.join("omarchy/shell.json")
    }

    fn hyprland_lua_path(&self) -> PathBuf {
        self.config_home.join("hypr/hyprland.lua")
    }

    fn bindings_lua_path(&self) -> PathBuf {
        self.config_home.join("hypr/bindings.lua")
    }

    fn unit_path(&self, name: &str) -> PathBuf {
        self.config_home.join("systemd/user").join(name)
    }

    fn bar_off_path(&self) -> PathBuf {
        self.state_home.join("omarchy/toggles/bar-off")
    }

    fn key_visualizer_hook_path(&self) -> PathBuf {
        self.data_home.join("runeshell/hooks/key-visualizer.lua")
    }

    fn read_shell_json(&self) -> Value {
        let raw = fs::read_to_string(self.shell_json_path()).expect("read shell.json");
        serde_json::from_str(&raw).expect("parse shell.json")
    }
}

#[test]
fn dry_run_makes_zero_filesystem_modifications_and_invokes_no_stubs() {
    let sb = TestSandbox::new();

    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "disabledPlugins": ["omarchy.notifications"],
            "bar": { "layout": { "left": [{ "id": "local.omarchy-startmenu" }] } },
            "plugins": [{ "id": "wmfeht.border-fx" }]
        }))
        .expect("serialize shell.json"),
    );
    write_file(
        &sb.hyprland_lua_path(),
        "local kc_path = os.getenv(\"HOME\") .. \"/.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua\"\n",
    );
    write_file(
        &sb.bindings_lua_path(),
        "-- user binding\no.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")\n",
    );
    write_file(&sb.bar_off_path(), "");
    write_file(
        &sb.config_home.join("hokum/config.kdl"),
        "// user hokum config\n",
    );
    write_file(
        &sb.data_home
            .join("dbus-1/services/app.hokum.Notifications.service"),
        "[D-BUS Service]\nName=org.freedesktop.Notifications\nSystemdService=hokum.service\n",
    );
    write_file(
        &sb.config_home
            .join("runeshell/extensions/user.custom/manifest.toml"),
        "id = \"user.custom\"\n",
    );
    write_file(&sb.unit_path("omarchy-startmenu.service"), "[Unit]\n");
    write_file(
        &sb.config_home
            .join("omarchy/plugins/local.omarchy-startmenu/manifest.json"),
        "{}\n",
    );

    let before_config = snapshot_tree(&sb.config_home);
    let before_data = snapshot_tree(&sb.data_home);
    let before_state = snapshot_tree(&sb.state_home);
    let before_bin = snapshot_tree(&sb.bin_dir);

    // 1. Default Quickshell-free --dry-run
    let install_out = sb.run_script(
        "install-local.sh",
        &[
            "--dry-run",
            "--binary",
            sb.dummy_binary.to_str().expect("utf8 path"),
        ],
        Some("test-hypr-sig"),
    );
    assert!(
        install_out.status.success(),
        "install --dry-run failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    let install_stdout = String::from_utf8_lossy(&install_out.stdout);
    assert!(install_stdout.contains("[dry-run]"));
    assert!(install_stdout.contains("omarchy-launch-shell"));
    assert!(install_stdout.contains("omarchy-restart-shell"));
    assert!(install_stdout.contains("hokum.service"));
    assert!(install_stdout.contains("org.runeshell.Notifications.service"));
    assert!(install_stdout.contains("key-visualizer.lua"));
    assert!(install_stdout.contains("quickshell kill"));
    assert!(install_stdout.contains("hyprctl reload"));

    assert_eq!(snapshot_tree(&sb.config_home), before_config);
    assert_eq!(snapshot_tree(&sb.data_home), before_data);
    assert_eq!(snapshot_tree(&sb.state_home), before_state);
    assert_eq!(snapshot_tree(&sb.bin_dir), before_bin);
    assert!(
        sb.invocations().is_empty(),
        "install --dry-run must not invoke external tools, got: {:?}",
        sb.invocations()
    );

    // 2. --keep-quickshell --dry-run
    let keep_qs_out = sb.run_script(
        "install-local.sh",
        &[
            "--dry-run",
            "--keep-quickshell",
            "--binary",
            sb.dummy_binary.to_str().expect("utf8 path"),
        ],
        Some("test-hypr-sig"),
    );
    assert!(
        keep_qs_out.status.success(),
        "install --dry-run --keep-quickshell failed: {}",
        String::from_utf8_lossy(&keep_qs_out.stderr)
    );
    let keep_qs_stdout = String::from_utf8_lossy(&keep_qs_out.stdout);
    assert!(keep_qs_stdout.contains("local.runeshell-bar"));
    assert_eq!(snapshot_tree(&sb.config_home), before_config);
    assert_eq!(snapshot_tree(&sb.data_home), before_data);
    assert_eq!(snapshot_tree(&sb.state_home), before_state);
    assert_eq!(snapshot_tree(&sb.bin_dir), before_bin);
    assert!(sb.invocations().is_empty());

    // 3. Uninstall --dry-run
    let uninstall_out = sb.run_script(
        "uninstall-local.sh",
        &["--dry-run", "--purge-config"],
        Some("test-hypr-sig"),
    );
    assert!(
        uninstall_out.status.success(),
        "uninstall --dry-run failed: {}",
        String::from_utf8_lossy(&uninstall_out.stderr)
    );
    let uninstall_stdout = String::from_utf8_lossy(&uninstall_out.stdout);
    assert!(uninstall_stdout.contains("[dry-run]"));
    assert!(uninstall_stdout.contains("purge user config"));
    assert!(uninstall_stdout.contains("managed shims"));
    assert!(uninstall_stdout.contains("unmask hokum.service"));
    assert!(uninstall_stdout.contains("org.runeshell.Notifications.service"));

    assert_eq!(snapshot_tree(&sb.config_home), before_config);
    assert_eq!(snapshot_tree(&sb.data_home), before_data);
    assert_eq!(snapshot_tree(&sb.state_home), before_state);
    assert_eq!(snapshot_tree(&sb.bin_dir), before_bin);
    assert!(
        sb.invocations().is_empty(),
        "uninstall --dry-run must not invoke external tools, got: {:?}",
        sb.invocations()
    );
}

#[test]
fn install_local_full_flow_cutover_order_and_idempotency() {
    let sb = TestSandbox::new();

    // Pre-existing regular binary at `$BIN_DIR/omarchy-startmenu` must be replaced by symlink.
    write_executable(
        &sb.bin_dir.join("omarchy-startmenu"),
        "#!/usr/bin/env bash\necho legacy standalone startmenu\n",
    );

    // Pre-existing temporary `local.runeshell-bar` placeholder plugin must be removed in
    // default Quickshell-free cutover mode.
    let stale_bar_plugin = sb.config_home.join("omarchy/plugins/local.runeshell-bar");
    write_file(&stale_bar_plugin.join("manifest.json"), "{}\n");
    write_file(&stale_bar_plugin.join("Bar.qml"), "import QtQuick\n");

    // Pre-existing stale bundled extension (must be cleaned up on atomic swap)
    write_file(
        &sb.data_home
            .join("runeshell/extensions/stale.removed/init.luau"),
        "-- stale extension\n",
    );
    // Pre-existing user override (must NEVER be touched)
    let user_override = sb
        .config_home
        .join("runeshell/extensions/user.custom/init.luau");
    write_file(&user_override, "-- user override\nreturn {}\n");

    // Pre-existing user Hokum config (must NEVER be overwritten by install-local.sh)
    let hokum_config = sb.config_home.join("hokum/config.kdl");
    let hokum_config_initial = "// user hokum config\ntheme \"custom-user-theme\"\n";
    write_file(&hokum_config, hokum_config_initial);

    // Pre-existing Omarchy shell.json mirroring a real user migration from coexistence mode:
    // - `.bar.id = "local.runeshell-bar"`
    // - dropped plugins in `.plugins`, `.bar.layout.centerBegin`, and `.disabledPlugins`
    // - `omarchy.agents` with custom `providers` map (must migrate -> `runeshell.agents`)
    // - missing `runeshell.audio` & `runeshell.bluetooth` (must be wired into `bar.layout.right`)
    // - `runeshellOwnedPlugins` + stale `omarchy.bar` in `disabledPlugins`
    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "disabledPlugins": [
                "omarchy.notifications",
                "omarchy.osd",
                "omarchy.bar",
                "com.omastorm.radar",
                "felixzsh.key-visualizer",
                "io.github.ilkaydnc.omargb",
                "omarchy.image-picker"
            ],
            "runeshellOwnedPlugins": [
                "felixzsh.key-visualizer",
                "io.github.ilkaydnc.omargb",
                "omarchy.image-picker"
            ],
            "plugins": [
                { "id": "wmfeht.border-fx" },
                { "id": "omakade.guide" },
                { "id": "user.keep-me" }
            ],
            "pluginSettings": {
                "omarchy.tray": {
                    "pinned": ["hokum", "discord"]
                }
            },
            "bar": {
                "id": "local.runeshell-bar",
                "position": "top",
                "layout": {
                    "left": [
                        { "id": "local.omarchy-startmenu" },
                        { "id": "omarchy.workspaces" }
                    ],
                    "centerBegin": [
                        { "id": "omarchy.indicators", "alwaysShow": true },
                        { "id": "com.omastorm.radar" },
                        { "id": "felixzsh.key-visualizer", "lingerMs": 1000 }
                    ],
                    "center": [
                        { "id": "omarchy.clock", "format": "HH:mm" }
                    ],
                    "right": [
                        { "id": "omarchy.network" },
                        {
                            "id": "omarchy.agents",
                            "providers": {
                                "codex": { "enabled": false },
                                "cursor": { "enabled": false }
                            }
                        },
                        { "id": "omarchy.power" }
                    ]
                }
            }
        }))
        .expect("serialize initial shell.json"),
    );

    // Pre-existing broken symlink for bar-off toggle must still be removed cleanly
    fs::create_dir_all(sb.bar_off_path().parent().expect("bar-off parent"))
        .expect("create toggles dir");
    std::os::unix::fs::symlink("/nonexistent/bar-off-target", sb.bar_off_path())
        .expect("create broken bar-off symlink");

    // Pre-existing hyprland.lua referencing the legacy Quickshell plugin key-visualizer hook
    // plus a commented mention that must remain untouched.
    write_file(
        &sb.hyprland_lua_path(),
        "\
-- User Hyprland config
require(\"hypr.bindings\")
-- Comment mentioning /.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua

-- [key-visualizer] capture hook (managed by the plugin; safe to remove)
local kc_path = os.getenv(\"HOME\") .. \"/.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua\"
local kc_file = io.open(kc_path, \"r\")
if kc_file then kc_file:close(); dofile(kc_path) end
",
    );

    // Pre-existing Hyprland bindings.lua with unrelated user bindings and old startmenu block
    write_file(
        &sb.bindings_lua_path(),
        "\
-- User custom bindings
o.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")

-- omarchy-startmenu: super-space start
-- Replaces Omarchy's default SUPER + SPACE root menu while installed.
o.rebind(\"SUPER + SPACE\", \"Start menu\", \"/old/bin/omarchy-startmenu toggle\")
-- omarchy-startmenu: super-space end
",
    );

    let out = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        Some("test-hypr-sig"),
    );
    assert!(
        out.status.success(),
        "install-local.sh failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // 1. Binary installed with 0755 & pre-existing regular omarchy-startmenu replaced by symlink
    let installed_bin = sb.bin_dir.join("runeshell");
    let startmenu_link = sb.bin_dir.join("omarchy-startmenu");
    assert!(installed_bin.is_file());
    assert_eq!(file_mode(&installed_bin), 0o755);
    assert_eq!(
        fs::read(&installed_bin).expect("read installed bin"),
        fs::read(&sb.dummy_binary).expect("read dummy bin")
    );
    assert!(
        fs::symlink_metadata(&startmenu_link)
            .expect("symlink metadata")
            .file_type()
            .is_symlink(),
        "pre-existing regular file at omarchy-startmenu should be replaced by a symlink"
    );
    assert_eq!(
        fs::read_link(&startmenu_link).expect("read_link"),
        installed_bin
    );

    // 1b. Managed Omarchy shell shims installed with 0755 & marker
    let launch_shim = sb.bin_dir.join("omarchy-launch-shell");
    let restart_shim = sb.bin_dir.join("omarchy-restart-shell");
    assert!(launch_shim.is_file());
    assert!(restart_shim.is_file());
    assert_eq!(file_mode(&launch_shim), 0o755);
    assert_eq!(file_mode(&restart_shim), 0o755);
    let launch_shim_text = fs::read_to_string(&launch_shim).expect("read launch shim");
    let restart_shim_text = fs::read_to_string(&restart_shim).expect("read restart shim");
    assert!(launch_shim_text.contains("# managed-by: runeshell"));
    assert!(launch_shim_text.contains("systemctl --user start runeshell.service"));
    assert!(restart_shim_text.contains("# managed-by: runeshell"));
    assert!(restart_shim_text.contains("systemctl --user restart runeshell.service"));

    // 2. Bundled extensions synced atomically, stale removed, user override untouched, types & hook installed
    let ext_dest = sb.data_home.join("runeshell/extensions");
    assert!(ext_dest.join("omarchy.clock/manifest.toml").is_file());
    assert!(
        ext_dest
            .join("omarchy.theme-picker/manifest.toml")
            .is_file()
    );
    assert!(
        ext_dest
            .join("omarchy.background-picker/manifest.toml")
            .is_file()
    );
    assert!(
        ext_dest
            .join("local.omarchy-startmenu/manifest.toml")
            .is_file()
    );
    assert!(
        !ext_dest.join("stale.removed").exists(),
        "stale bundled extension should have been removed"
    );
    let data_entries: Vec<_> = fs::read_dir(sb.data_home.join("runeshell"))
        .expect("read data_dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !data_entries.iter().any(|n| n.starts_with("extensions.")),
        "leftover staging/backup dirs found: {data_entries:?}"
    );
    assert_eq!(
        fs::read_to_string(&user_override).expect("read user override"),
        "-- user override\nreturn {}\n"
    );
    assert_eq!(
        fs::read_to_string(&hokum_config).expect("read hokum config.kdl"),
        hokum_config_initial,
        "install-local.sh must leave existing hokum/config.kdl completely unchanged"
    );
    let types_dest = sb.data_home.join("runeshell/types/runeshell.d.luau");
    assert_eq!(
        fs::read(&types_dest).expect("read installed types"),
        fs::read(repo_root().join("types/runeshell.d.luau")).expect("read repo types")
    );
    assert_eq!(file_mode(&sb.key_visualizer_hook_path()), 0o644);
    assert_eq!(
        fs::read(sb.key_visualizer_hook_path()).expect("read installed key-visualizer hook"),
        fs::read(repo_root().join("hooks/key-visualizer.lua")).expect("read repo hook")
    );

    // 3. Systemd unit rendered cleanly with quoted paths, 0644 mode, Conflicts, Type=notify, and
    //    malloc envs (without legacy RUNESHELL_HOKUM_CONFIG_HOME)
    let unit_path = sb.unit_path("runeshell.service");
    let unit_text = fs::read_to_string(&unit_path).expect("read rendered unit");
    assert_eq!(file_mode(&unit_path), 0o644);
    assert!(!unit_text.contains("@BIN@"));
    assert!(!unit_text.contains("@EXTENSIONS_DIR@"));
    assert!(unit_text.contains("Type=notify"));
    assert!(
        unit_text.contains("Conflicts=hokum.service mako.service dunst.service swaync.service")
    );
    assert!(unit_text.contains(&format!("ExecStart=\"{}\" daemon", installed_bin.display())));
    assert!(unit_text.contains(&format!(
        "Environment=\"RUNESHELL_EXTENSIONS_DIR={}\"",
        ext_dest.display()
    )));
    assert!(
        !unit_text.contains("RUNESHELL_HOKUM_CONFIG_HOME"),
        "rendered unit must not contain legacy RUNESHELL_HOKUM_CONFIG_HOME:\n{unit_text}"
    );
    assert_eq!(
        unit_text
            .lines()
            .filter(|line| *line == "Environment=MALLOC_ARENA_MAX=2")
            .count(),
        1
    );
    assert_eq!(
        unit_text
            .lines()
            .filter(|line| *line == "Environment=MALLOC_MMAP_THRESHOLD_=131072")
            .count(),
        1
    );

    // 3b. Managed D-Bus activation file installed with 0644 mode & marker
    let dbus_service = sb
        .data_home
        .join("dbus-1/services/org.runeshell.Notifications.service");
    assert!(dbus_service.is_file());
    assert_eq!(file_mode(&dbus_service), 0o644);
    let dbus_service_text = fs::read_to_string(&dbus_service).expect("read dbus service");
    assert!(dbus_service_text.contains("# managed-by: runeshell"));
    assert!(dbus_service_text.contains("[D-BUS Service]"));
    assert!(dbus_service_text.contains("Name=org.freedesktop.Notifications"));
    assert!(dbus_service_text.contains(&format!("Exec={} daemon", installed_bin.display())));
    assert!(dbus_service_text.contains("SystemdService=runeshell.service"));

    // 4. Temporary `local.runeshell-bar` removed & shell.json cleaned for Quickshell-free mode
    assert!(
        !stale_bar_plugin.exists(),
        "temporary local.runeshell-bar directory must be removed in Quickshell-free mode"
    );
    assert_eq!(file_mode(&sb.shell_json_path()), 0o644);
    let shell_val = sb.read_shell_json();
    assert!(
        shell_val["bar"].get("id").is_none(),
        "local.runeshell-bar .bar.id must be cleared, got: {}",
        shell_val["bar"]
    );
    assert!(shell_val.get("runeshellOwnedPlugins").is_none());
    assert_eq!(shell_val["disabledPlugins"], json!(["omarchy.osd"]));
    assert_eq!(
        shell_val["pluginSettings"]["omarchy.tray"]["pinned"],
        json!(["discord"])
    );
    assert_eq!(shell_val["plugins"], json!([{ "id": "user.keep-me" }]));
    assert_eq!(
        shell_val["bar"]["layout"]["centerBegin"],
        json!([
            { "id": "omarchy.indicators", "alwaysShow": true },
            { "id": "felixzsh.key-visualizer", "lingerMs": 1000 }
        ])
    );
    assert_eq!(
        shell_val["bar"]["layout"]["right"],
        json!([
            { "id": "omarchy.network" },
            { "id": "runeshell.audio" },
            { "id": "runeshell.bluetooth" },
            { "id": "runeshell.notifications" },
            {
                "id": "runeshell.agents",
                "providers": {
                    "codex": { "enabled": false },
                    "cursor": { "enabled": false }
                }
            },
            { "id": "omarchy.power" }
        ])
    );
    assert_eq!(shell_val["bar"]["layout"]["center"][0]["format"], "HH:mm");
    assert_eq!(
        shell_val["bar"]["layout"]["left"][0]["id"],
        "local.omarchy-startmenu"
    );

    // 5. Broken bar-off symlink removed
    assert!(fs::symlink_metadata(sb.bar_off_path()).is_err());

    // 6. hyprland.lua decoupled cleanly with reversible original marker (comment untouched)
    //    AND appends PATH-precedence block placing `$bin_dir` ahead of `$OMARCHY_PATH/bin`.
    assert_eq!(file_mode(&sb.hyprland_lua_path()), 0o644);
    let hyprland_text = fs::read_to_string(sb.hyprland_lua_path()).expect("read hyprland.lua");
    assert!(
        hyprland_text.contains(
            "-- Comment mentioning /.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua"
        ),
        "comments in hyprland.lua must not be rewritten:\n{hyprland_text}"
    );
    assert!(
        hyprland_text.contains("-- runeshell: key-visualizer-hook start\n-- runeshell: key-visualizer-hook original: local kc_path = os.getenv(\"HOME\") .. \"/.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua\"\nlocal kc_path = os.getenv(\"HOME\") .. \"/.local/share/runeshell/hooks/key-visualizer.lua\"\n-- runeshell: key-visualizer-hook end"),
        "unexpected hyprland.lua:\n{hyprland_text}"
    );
    assert!(
        hyprland_text.contains("-- runeshell: path-precedence start")
            && hyprland_text.contains(&format!("local rs_bin = \"{}\"", sb.bin_dir.display()))
            && hyprland_text.contains("hl.env(\"PATH\", table.concat(kept, \":\"))")
            && hyprland_text.contains("-- runeshell: path-precedence end"),
        "expected PATH-precedence block in hyprland.lua:\n{hyprland_text}"
    );

    // 7. bindings.lua replaced old startmenu block with full runeshell block & preserved 0644 mode
    assert_eq!(file_mode(&sb.bindings_lua_path()), 0o644);
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    assert!(bindings_text.contains("o.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")"));
    assert!(!bindings_text.contains("-- omarchy-startmenu: super-space start"));
    assert!(!bindings_text.contains("/old/bin/omarchy-startmenu toggle"));
    for expected in [
        "-- runeshell: bindings start".to_owned(),
        format!(
            "o.rebind(\"SUPER + SPACE\", \"Start menu\", \"{} ipc call shell toggle-launcher\")",
            installed_bin.display()
        ),
        format!(
            "o.rebind(\"SUPER + SHIFT + code:201\", \"Start menu\", \"{} ipc call shell toggle-launcher\")",
            installed_bin.display()
        ),
        format!(
            "o.rebind(\"SUPER + ALT + SPACE\", \"Apps\", \"{} toggle apps\")",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + C\", \"Capture menu\", \"{} toggle capture\")",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + O\", \"Toggle menu\", \"{} toggle toggle\")",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + H\", \"Hardware menu\", \"{} toggle hardware\")",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"SUPER + ESCAPE\", \"System menu\", \"{} toggle system\")",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"XF86PowerOff\", \"Power menu\", \"{} toggle system\", {{ locked = true }})",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"SUPER + K\", \"Keybindings\", \"{} toggle learn.keybindings\")",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + S\", \"Share\", \"{} toggle share\")",
            startmenu_link.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + T\", \"Theme picker\", \"{} picker theme\")",
            installed_bin.display()
        ),
        format!(
            "o.rebind(\"SUPER + SHIFT + CTRL + SPACE\", \"Theme picker\", \"{} picker theme\")",
            installed_bin.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + W\", \"Background picker\", \"{} picker background\")",
            installed_bin.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + SPACE\", \"Background picker\", \"{} picker background\")",
            installed_bin.display()
        ),
        "o.rebind(\"SUPER + CTRL + A\", \"Audio\", \"omarchy-shell shell toggle runeshell.audio\")"
            .to_owned(),
        "o.rebind(\"SUPER + CTRL + B\", \"Bluetooth\", \"omarchy-shell shell toggle runeshell.bluetooth\")"
            .to_owned(),
        "o.rebind(\"SUPER + CTRL + D\", \"Display\", \"omarchy-shell shell toggle omarchy.monitor\")"
            .to_owned(),
        "o.rebind(\"SUPER + CTRL + ALT + D\", \"Calendar\", \"omarchy-shell shell toggle omarchy.clock\")"
            .to_owned(),
        format!(
            "o.rebind(\"SUPER + CTRL + E\", \"Emojis\", \"{} ipc call shell toggle-modal runeshell.emojis\")",
            installed_bin.display()
        ),
        "o.rebind(\"SUPER + CTRL + ALT + E\", \"World clock\", \"omarchy-shell shell toggle omarchy.elsewhen\")"
            .to_owned(),
        "o.rebind(\"SUPER + CTRL + N\", \"Network\", \"omarchy-shell shell toggle omarchy.network\")"
            .to_owned(),
        "o.rebind(\"SUPER + CTRL + P\", \"Power\", \"omarchy-shell shell toggle omarchy.power\")"
            .to_owned(),
        format!(
            "o.rebind(\"SUPER + CTRL + R\", \"Set reminder\", \"{} ipc call shell toggle-modal runeshell.reminders\")",
            installed_bin.display()
        ),
        format!(
            "o.rebind(\"SUPER + CTRL + V\", \"Clipboard manager\", \"{} ipc call shell toggle-modal runeshell.clipboard\")",
            installed_bin.display()
        ),
        "o.rebind(\"SUPER + CTRL + X\", \"Agents\", \"omarchy-shell shell toggle runeshell.agents\")"
            .to_owned(),
        "\"omarchy-shell -q shell togglePanelAt right \" .. panel".to_owned(),
        "o.rebind(\"SUPER + comma\", \"Invoke newest notification\", \"omarchy-shell notifications act\")"
            .to_owned(),
        "o.rebind(\"SUPER + ALT + comma\", \"Dismiss notification\", \"omarchy-shell notifications dismissOne\")"
            .to_owned(),
        "o.rebind(\"SUPER + SHIFT + comma\", \"Dismiss all notifications\", \"omarchy-shell notifications dismissAll\")"
            .to_owned(),
        "o.rebind(\"SUPER + CTRL + ALT + comma\", \"Toggle Do Not Disturb\", \"omarchy-shell notifications toggleDnd\")"
            .to_owned(),
        "o.rebind(\"SUPER + CTRL + comma\", \"Notification center\", \"omarchy-shell shell toggle runeshell.notifications\")"
            .to_owned(),
        "o.rebind(\"SUPER + SHIFT + ALT + comma\", \"Notification history\", \"omarchy-shell notifications showHistory\")"
            .to_owned(),
        "o.rebind(\"XF86AudioRaiseVolume\", \"Volume up\", \"omarchy-audio-output-volume raise\", { locked = true, repeating = true })"
            .to_owned(),
        "o.rebind(\"XF86AudioPlay\", \"Play\", \"omarchy-shell media playPause\", { locked = true })"
            .to_owned(),
        "-- runeshell: bindings end".to_owned(),
    ] {
        assert!(
            bindings_text.contains(&expected),
            "missing binding `{expected}` in bindings.lua:\n{bindings_text}"
        );
    }

    // 8. External command cutover order: disable old startmenu -> stop live omarchy-launch-shell
    //    & quickshell -> daemon-reload -> enable runeshell.service (without --now) -> restart
    //    runeshell.service -> hyprctl reload + configerrors.
    let calls = sb.invocations();
    let expected_qs_kill = format!(
        "quickshell kill -p {}/shell --any-display",
        sb.omarchy_path.display()
    );
    let pos_disable_old = calls
        .iter()
        .position(|c| c == "systemctl --user disable --now omarchy-startmenu.service")
        .unwrap_or_else(|| panic!("missing disable omarchy-startmenu.service in {calls:?}"));
    let pos_pkill = calls
        .iter()
        .position(|c| c == "pkill -TERM -f /omarchy-launch-shell$")
        .unwrap_or_else(|| panic!("missing pkill omarchy-launch-shell in {calls:?}"));
    let pos_qs_kill = calls
        .iter()
        .position(|c| c == &expected_qs_kill)
        .unwrap_or_else(|| panic!("missing `{expected_qs_kill}` in {calls:?}"));
    let pos_daemon_reload = calls
        .iter()
        .position(|c| c == "systemctl --user daemon-reload")
        .unwrap_or_else(|| panic!("missing daemon-reload in {calls:?}"));
    let pos_enable = calls
        .iter()
        .position(|c| c == "systemctl --user enable runeshell.service")
        .unwrap_or_else(|| {
            panic!("missing `enable runeshell.service` (without --now) in {calls:?}")
        });
    let pos_restart = calls
        .iter()
        .position(|c| c == "systemctl --user restart runeshell.service")
        .unwrap_or_else(|| panic!("missing restart runeshell.service in {calls:?}"));
    assert!(
        !calls.iter().any(|c| c.starts_with("omarchy-restart-shell")),
        "Quickshell-free cutover must not invoke omarchy-restart-shell: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c == "systemctl --user enable --now runeshell.service"),
        "must not pass --now to enable before restart (avoids double-starting service): {calls:?}"
    );
    assert!(
        pos_disable_old < pos_pkill
            && pos_pkill < pos_qs_kill
            && pos_qs_kill < pos_daemon_reload
            && pos_daemon_reload < pos_enable
            && pos_enable < pos_restart,
        "cutover order violated; got calls: {calls:?}"
    );
    assert!(calls.iter().any(|c| c == "hyprctl reload"));
    assert!(calls.iter().any(|c| c == "hyprctl configerrors"));

    // 9. Idempotency: running install-local.sh a second time yields identical files
    let first_shell = fs::read_to_string(sb.shell_json_path()).expect("read shell.json 1");
    let first_hypr = fs::read_to_string(sb.hyprland_lua_path()).expect("read hyprland.lua 1");
    let first_bindings = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings 1");
    let first_unit = fs::read_to_string(&unit_path).expect("read unit 1");
    let first_launch_shim = fs::read_to_string(&launch_shim).expect("read launch shim 1");
    let first_restart_shim = fs::read_to_string(&restart_shim).expect("read restart shim 1");

    let out2 = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        Some("test-hypr-sig"),
    );
    assert!(
        out2.status.success(),
        "second install-local.sh run failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );

    assert_eq!(
        fs::read_to_string(sb.shell_json_path()).expect("read shell.json 2"),
        first_shell
    );
    assert_eq!(
        fs::read_to_string(sb.hyprland_lua_path()).expect("read hyprland.lua 2"),
        first_hypr
    );
    assert_eq!(
        fs::read_to_string(sb.bindings_lua_path()).expect("read bindings 2"),
        first_bindings
    );
    assert_eq!(
        fs::read_to_string(&unit_path).expect("read unit 2"),
        first_unit
    );
    assert_eq!(
        fs::read_to_string(&launch_shim).expect("read launch shim 2"),
        first_launch_shim
    );
    assert_eq!(
        fs::read_to_string(&restart_shim).expect("read restart shim 2"),
        first_restart_shim
    );
    assert_eq!(
        fs::read_to_string(&hokum_config).expect("read hokum config.kdl 2"),
        hokum_config_initial
    );
}

#[test]
fn install_local_handles_spaces_and_special_chars_in_paths() {
    let sb = TestSandbox::with_dir_names("my o'brien bin 100%", "my share data %dir");
    write_file(
        &sb.hyprland_lua_path(),
        "require(\"default.hypr.omarchy\")\n",
    );

    let out = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        out.status.success(),
        "install-local.sh with spaces/quotes/% failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let installed_bin = sb.bin_dir.join("runeshell");
    let startmenu_link = sb.bin_dir.join("omarchy-startmenu");
    let ext_dest = sb.data_home.join("runeshell/extensions");
    assert!(installed_bin.is_file());
    assert!(ext_dest.join("omarchy.clock/manifest.toml").is_file());
    assert!(sb.key_visualizer_hook_path().is_file());

    // Systemd unit quotes paths and escapes `%` -> `%%`.
    let unit_text =
        fs::read_to_string(sb.unit_path("runeshell.service")).expect("read rendered unit");
    let expected_systemd_bin = installed_bin.display().to_string().replace('%', "%%");
    let expected_systemd_ext = ext_dest.display().to_string().replace('%', "%%");
    assert!(
        unit_text.contains(&format!("ExecStart=\"{expected_systemd_bin}\" daemon")),
        "missing escaped ExecStart in:\n{unit_text}"
    );
    assert!(
        unit_text.contains(&format!(
            "Environment=\"RUNESHELL_EXTENSIONS_DIR={expected_systemd_ext}\""
        )),
        "missing escaped Environment in:\n{unit_text}"
    );
    assert!(
        !unit_text.contains("RUNESHELL_HOKUM_CONFIG_HOME"),
        "rendered unit must not contain legacy RUNESHELL_HOKUM_CONFIG_HOME:\n{unit_text}"
    );
    assert!(
        unit_text.contains("Environment=MALLOC_ARENA_MAX=2"),
        "missing MALLOC_ARENA_MAX=2 in:\n{unit_text}"
    );
    assert!(
        unit_text.contains("Environment=MALLOC_MMAP_THRESHOLD_=131072"),
        "missing MALLOC_MMAP_THRESHOLD_=131072 in:\n{unit_text}"
    );
    let dbus_text = fs::read_to_string(
        sb.data_home
            .join("dbus-1/services/org.runeshell.Notifications.service"),
    )
    .expect("read rendered dbus service");
    let expected_posix_bin = installed_bin.display().to_string().replace('\'', "'\\''");
    assert!(
        dbus_text.contains(&format!("Exec='{expected_posix_bin}' daemon")),
        "missing shell-quoted Exec in D-Bus activation file:\n{dbus_text}"
    );
    assert!(
        !sb.config_home.join("hokum/config.kdl").exists(),
        "install-local.sh must not create hokum/config.kdl when absent"
    );

    // bindings.lua POSIX single-quotes `$bin_path`/`$startmenu_link` (`'` -> `'\''`) and Lua-escapes `\` -> `\\`.
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    let expected_lua_bin = installed_bin.display().to_string().replace('\'', "'\\\\''");
    let expected_lua_startmenu = startmenu_link
        .display()
        .to_string()
        .replace('\'', "'\\\\''");
    let expected_line = format!(
        "o.rebind(\"SUPER + SPACE\", \"Start menu\", \"'{expected_lua_bin}' ipc call shell toggle-launcher\")",
    );
    let expected_apps_line = format!(
        "o.rebind(\"SUPER + ALT + SPACE\", \"Apps\", \"'{expected_lua_startmenu}' toggle apps\")",
    );
    let expected_theme_line = format!(
        "o.rebind(\"SUPER + CTRL + T\", \"Theme picker\", \"'{expected_lua_bin}' picker theme\")",
    );
    let expected_bg_line = format!(
        "o.rebind(\"SUPER + CTRL + W\", \"Background picker\", \"'{expected_lua_bin}' picker background\")",
    );
    let expected_clip_line = format!(
        "o.rebind(\"SUPER + CTRL + V\", \"Clipboard manager\", \"'{expected_lua_bin}' ipc call shell toggle-modal runeshell.clipboard\")",
    );
    let expected_emojis_line = format!(
        "o.rebind(\"SUPER + CTRL + E\", \"Emojis\", \"'{expected_lua_bin}' ipc call shell toggle-modal runeshell.emojis\")",
    );
    let expected_reminders_line = format!(
        "o.rebind(\"SUPER + CTRL + R\", \"Set reminder\", \"'{expected_lua_bin}' ipc call shell toggle-modal runeshell.reminders\")",
    );
    assert!(
        bindings_text.contains(&expected_line)
            && bindings_text.contains(&expected_apps_line)
            && bindings_text.contains(&expected_theme_line)
            && bindings_text.contains(&expected_bg_line)
            && bindings_text.contains(&expected_clip_line)
            && bindings_text.contains(&expected_emojis_line)
            && bindings_text.contains(&expected_reminders_line),
        "expected POSIX+Lua-escaped paths in bindings.lua:\nactual:\n{bindings_text}"
    );
    // Newly created shell.json & bindings.lua get mode 0644 (not mktemp's 0600).
    assert_eq!(file_mode(&sb.shell_json_path()), 0o644);
    assert_eq!(file_mode(&sb.bindings_lua_path()), 0o644);
    let hypr_text = fs::read_to_string(sb.hyprland_lua_path()).expect("read hyprland.lua");
    assert!(
        hypr_text.contains(&format!("local rs_bin = \"{}\"", sb.bin_dir.display())),
        "expected rs_bin path in hyprland.lua:\n{hypr_text}"
    );
}

#[test]
fn install_local_initializes_shell_json_from_omarchy_default_when_absent_and_falls_back_to_omarchy_shell()
 {
    // 1. Default Quickshell-free mode initializes shell.json from default_shell and migrates
    //    stock omarchy.agents/audio/bluetooth -> runeshell.* without duplicates.
    let sb_free = TestSandbox::new();
    write_file(
        &sb_free.omarchy_path.join("config/omarchy/shell.json"),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "bar": {
                "position": "top",
                "layout": {
                    "left": [{ "id": "omarchy.menu" }, { "id": "omarchy.workspaces" }],
                    "right": [
                        { "id": "omarchy.agents" },
                        { "id": "omarchy.bluetooth" },
                        { "id": "omarchy.audio" },
                        { "id": "omarchy.network" }
                    ]
                }
            }
        }))
        .expect("serialize default shell.json"),
    );
    assert!(!sb_free.shell_json_path().exists());

    let out_free = sb_free.run_script(
        "install-local.sh",
        &[
            "--binary",
            sb_free.dummy_binary.to_str().expect("utf8 path"),
        ],
        None,
    );
    assert!(
        out_free.status.success(),
        "Quickshell-free install failed: {}",
        String::from_utf8_lossy(&out_free.stderr)
    );
    assert_eq!(file_mode(&sb_free.shell_json_path()), 0o644);
    let free_val = sb_free.read_shell_json();
    assert!(free_val["bar"].get("id").is_none());
    assert_eq!(
        free_val["bar"]["layout"]["right"],
        json!([
            { "id": "runeshell.agents" },
            { "id": "runeshell.bluetooth" },
            { "id": "runeshell.audio" },
            { "id": "runeshell.notifications" },
            { "id": "omarchy.network" }
        ])
    );

    // 2. `--keep-quickshell` mode initializes from default_shell, installs `local.runeshell-bar`,
    //    and falls back to `omarchy-shell shell rescanPlugins` when `omarchy-restart-shell` is absent.
    let sb = TestSandbox::new();
    fs::remove_file(sb.fake_bin.join("omarchy-restart-shell"))
        .expect("remove omarchy-restart-shell stub");

    write_file(
        &sb.omarchy_path.join("config/omarchy/shell.json"),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "bar": {
                "position": "top",
                "layout": {
                    "left": [{ "id": "omarchy.menu" }, { "id": "omarchy.workspaces" }]
                }
            }
        }))
        .expect("serialize default shell.json"),
    );
    assert!(!sb.shell_json_path().exists());

    let out = sb.run_script(
        "install-local.sh",
        &[
            "--keep-quickshell",
            "--binary",
            sb.dummy_binary.to_str().expect("utf8 path"),
        ],
        None,
    );
    assert!(
        out.status.success(),
        "install-local.sh --keep-quickshell failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert_eq!(file_mode(&sb.shell_json_path()), 0o644);
    let shell_val = sb.read_shell_json();
    assert_eq!(shell_val["bar"]["id"], "local.runeshell-bar");
    assert_eq!(shell_val["bar"]["layout"]["left"][0]["id"], "omarchy.menu");
    assert_eq!(
        shell_val["bar"]["layout"]["left"][1]["id"],
        "omarchy.workspaces"
    );
    assert!(
        sb.config_home
            .join("omarchy/plugins/local.runeshell-bar/manifest.json")
            .is_file()
    );
    assert!(!sb.bin_dir.join("omarchy-launch-shell").exists());
    assert!(!sb.bin_dir.join("omarchy-restart-shell").exists());

    let calls = sb.invocations();
    assert!(
        calls
            .iter()
            .any(|c| c == "omarchy-shell shell rescanPlugins"),
        "expected fallback to omarchy-shell shell rescanPlugins during --keep-quickshell install, got {calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.starts_with("pkill")),
        "--keep-quickshell must not pkill omarchy-launch-shell: {calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.starts_with("quickshell")),
        "--keep-quickshell must not invoke quickshell kill: {calls:?}"
    );
}

#[test]
fn missing_jq_fails_cleanly_without_mutating_files() {
    let sb = TestSandbox::new();
    fs::remove_file(sb.fake_bin.join("jq")).expect("remove jq from hermetic PATH");

    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "disabledPlugins": ["omarchy.bar"]
        }))
        .expect("serialize shell.json"),
    );
    write_executable(&sb.bin_dir.join("runeshell"), "#!/usr/bin/env bash\n");

    let before_bin = snapshot_tree(&sb.bin_dir);
    let before_config = snapshot_tree(&sb.config_home);
    let before_data = snapshot_tree(&sb.data_home);
    let before_state = snapshot_tree(&sb.state_home);

    let install_out = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        Some("test-hypr-sig"),
    );
    assert!(!install_out.status.success());
    assert!(
        String::from_utf8_lossy(&install_out.stderr).contains("jq"),
        "expected jq error message, got: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    assert_eq!(snapshot_tree(&sb.bin_dir), before_bin);
    assert_eq!(snapshot_tree(&sb.config_home), before_config);
    assert_eq!(snapshot_tree(&sb.data_home), before_data);
    assert_eq!(snapshot_tree(&sb.state_home), before_state);
    assert!(sb.invocations().is_empty());

    let uninstall_out = sb.run_script("uninstall-local.sh", &[], Some("test-hypr-sig"));
    assert!(!uninstall_out.status.success());
    assert!(
        String::from_utf8_lossy(&uninstall_out.stderr).contains("jq"),
        "expected jq error message, got: {}",
        String::from_utf8_lossy(&uninstall_out.stderr)
    );
    assert_eq!(snapshot_tree(&sb.bin_dir), before_bin);
    assert_eq!(snapshot_tree(&sb.config_home), before_config);
    assert_eq!(snapshot_tree(&sb.data_home), before_data);
    assert_eq!(snapshot_tree(&sb.state_home), before_state);
    assert!(sb.invocations().is_empty());
}

#[test]
fn uninstall_local_restores_full_default_omarchy_stack_string_and_object_entries_and_purge_config()
{
    let sb = TestSandbox::new();

    // Seed an installed runeshell + managed shims + legacy omarchy-startmenu state.
    write_executable(&sb.bin_dir.join("runeshell"), "#!/usr/bin/env bash\n");
    std::os::unix::fs::symlink(
        sb.bin_dir.join("runeshell"),
        sb.bin_dir.join("omarchy-startmenu"),
    )
    .expect("create startmenu symlink");
    write_executable(
        &sb.bin_dir.join("omarchy-launch-shell"),
        "#!/usr/bin/env bash\n# managed-by: runeshell\nsystemctl --user start runeshell.service\n",
    );
    write_executable(
        &sb.bin_dir.join("omarchy-restart-shell"),
        "#!/usr/bin/env bash\n# managed-by: runeshell\nsystemctl --user restart runeshell.service\n",
    );
    write_file(&sb.unit_path("runeshell.service"), "[Unit]\n");
    write_file(&sb.unit_path("omarchy-startmenu.service"), "[Unit]\n");
    write_file(
        &sb.data_home
            .join("runeshell/extensions/omarchy.clock/init.luau"),
        "return {}\n",
    );
    write_file(&sb.key_visualizer_hook_path(), "-- bundled hook\n");
    write_file(&sb.state_home.join("runeshell/runtime.json"), "{}\n");
    let user_cfg_file = sb
        .config_home
        .join("runeshell/extensions/user.custom/init.luau");
    write_file(&user_cfg_file, "-- keep unless --purge-config\n");

    let bar_placeholder_dir = sb.config_home.join("omarchy/plugins/local.runeshell-bar");
    write_file(&bar_placeholder_dir.join("manifest.json"), "{}\n");
    write_file(
        &bar_placeholder_dir.join("Bar.qml"),
        "import QtQuick\nItem {}\n",
    );

    let legacy_plugin_dir = sb
        .config_home
        .join("omarchy/plugins/local.omarchy-startmenu");
    fs::create_dir_all(legacy_plugin_dir.parent().expect("plugins parent"))
        .expect("create plugins dir");
    std::os::unix::fs::symlink("/nonexistent/plugin-target", &legacy_plugin_dir)
        .expect("create broken legacy plugin symlink");

    fs::create_dir_all(sb.bar_off_path().parent().expect("toggles parent"))
        .expect("create toggles dir");
    std::os::unix::fs::symlink("/nonexistent/bar-off-target", sb.bar_off_path())
        .expect("create broken bar-off symlink");

    // Mix of object-form AND string-form entries across layout zones including runeshell.* widgets.
    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "disabledPlugins": ["omarchy.notifications", "omarchy.bar", "omarchy.osd"],
            "bar": {
                "id": "local.runeshell-bar",
                "position": "top",
                "layout": {
                    "left": [
                        { "id": "local.omarchy-startmenu", "custom": true },
                        { "id": "omarchy.workspaces" }
                    ],
                    "center": [
                        { "id": "omarchy.clock", "format": "HH:mm" }
                    ],
                    "right": [
                        "local.omarchy-startmenu",
                        { "id": "runeshell.audio" },
                        "runeshell.bluetooth",
                        { "id": "runeshell.notifications" },
                        {
                            "id": "runeshell.agents",
                            "providers": { "codex": { "enabled": false } }
                        },
                        "omarchy.power"
                    ]
                }
            }
        }))
        .expect("serialize installed shell.json"),
    );

    write_file(
        &sb.hyprland_lua_path(),
        "\
-- [key-visualizer] capture hook
-- runeshell: key-visualizer-hook start
-- runeshell: key-visualizer-hook original: local kc_path = os.getenv(\"HOME\") .. \"/.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua\"
local kc_path = os.getenv(\"HOME\") .. \"/.local/share/runeshell/hooks/key-visualizer.lua\"
-- runeshell: key-visualizer-hook end
local kc_file = io.open(kc_path, \"r\")
",
    );

    write_file(
        &sb.bindings_lua_path(),
        "\
-- User binding before
o.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")

-- omarchy-startmenu: super-space start
o.rebind(\"SUPER + SPACE\", \"Start menu\", \"/old/omarchy-startmenu toggle\")
-- omarchy-startmenu: super-space end

-- runeshell: bindings start
o.rebind(\"SUPER + SPACE\", \"Start menu\", \"/local/runeshell ipc call shell toggle-launcher\")
o.rebind(\"SUPER + ALT + SPACE\", \"Apps\", \"/local/omarchy-startmenu toggle apps\")
o.rebind(\"SUPER + CTRL + T\", \"Theme picker\", \"/local/runeshell picker theme\")
o.rebind(\"SUPER + SHIFT + CTRL + SPACE\", \"Theme picker\", \"/local/runeshell picker theme\")
o.rebind(\"SUPER + CTRL + W\", \"Background picker\", \"/local/runeshell picker background\")
o.rebind(\"SUPER + CTRL + SPACE\", \"Background picker\", \"/local/runeshell picker background\")
o.rebind(\"SUPER + CTRL + A\", \"Audio\", \"omarchy-shell shell toggle runeshell.audio\")
o.rebind(\"SUPER + CTRL + B\", \"Bluetooth\", \"omarchy-shell shell toggle runeshell.bluetooth\")
o.rebind(\"SUPER + CTRL + V\", \"Clipboard manager\", \"/local/runeshell ipc call shell toggle-modal runeshell.clipboard\")
o.rebind(\"SUPER + CTRL + X\", \"Agents\", \"omarchy-shell shell toggle runeshell.agents\")
-- runeshell: bindings end
",
    );

    // 1. Uninstall without --purge-config
    let out = sb.run_script("uninstall-local.sh", &[], Some("test-hypr-sig"));
    assert!(
        out.status.success(),
        "uninstall-local.sh failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Binaries, managed shims, units, hooks/data, state, Quickshell bar placeholder, legacy plugin
    // symlink, and bar-off symlink removed.
    assert!(!sb.bin_dir.join("runeshell").exists());
    assert!(fs::symlink_metadata(sb.bin_dir.join("omarchy-startmenu")).is_err());
    assert!(!sb.bin_dir.join("omarchy-launch-shell").exists());
    assert!(!sb.bin_dir.join("omarchy-restart-shell").exists());
    assert!(!sb.unit_path("runeshell.service").exists());
    assert!(!sb.unit_path("omarchy-startmenu.service").exists());
    assert!(!sb.key_visualizer_hook_path().exists());
    assert!(!sb.data_home.join("runeshell").exists());
    assert!(!sb.state_home.join("runeshell").exists());
    assert!(fs::symlink_metadata(&bar_placeholder_dir).is_err());
    assert!(fs::symlink_metadata(&legacy_plugin_dir).is_err());
    assert!(fs::symlink_metadata(sb.bar_off_path()).is_err());

    // User config preserved without --purge-config
    assert!(user_cfg_file.is_file());

    // hyprland.lua restored original key-visualizer hook line cleanly
    assert_eq!(file_mode(&sb.hyprland_lua_path()), 0o644);
    assert_eq!(
        fs::read_to_string(sb.hyprland_lua_path()).expect("read restored hyprland.lua"),
        "\
-- [key-visualizer] capture hook
local kc_path = os.getenv(\"HOME\") .. \"/.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua\"
local kc_file = io.open(kc_path, \"r\")
"
    );

    // bindings.lua stripped BOTH blocks, kept user binding cleanly, and preserved 0644 mode
    assert_eq!(file_mode(&sb.bindings_lua_path()), 0o644);
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    assert_eq!(
        bindings_text,
        "-- User binding before\no.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")\n"
    );

    // shell.json cleared `.bar.id`, removed legacy `omarchy.bar`, restored BOTH object-form and
    // string-form entries (including `runeshell.*` -> `omarchy.*` with custom config preserved!)
    assert_eq!(file_mode(&sb.shell_json_path()), 0o644);
    let shell_val = sb.read_shell_json();
    assert!(
        shell_val["bar"].get("id").is_none(),
        "expected .bar.id to be deleted on uninstall, got: {}",
        shell_val["bar"]
    );
    assert_eq!(
        shell_val["disabledPlugins"],
        json!(["omarchy.notifications", "omarchy.osd"])
    );
    assert_eq!(shell_val["bar"]["layout"]["left"][0]["id"], "omarchy.menu");
    assert_eq!(shell_val["bar"]["layout"]["left"][0]["custom"], true);
    assert_eq!(
        shell_val["bar"]["layout"]["left"][1]["id"],
        "omarchy.workspaces"
    );
    assert_eq!(shell_val["bar"]["layout"]["center"][0]["format"], "HH:mm");
    assert_eq!(
        shell_val["bar"]["layout"]["right"],
        json!([
            "omarchy.menu",
            { "id": "omarchy.audio" },
            "omarchy.bluetooth",
            { "id": "omarchy.notifications" },
            {
                "id": "omarchy.agents",
                "providers": { "codex": { "enabled": false } }
            },
            "omarchy.power"
        ])
    );

    // External tool calls verified
    let calls = sb.invocations();
    assert!(
        calls
            .iter()
            .any(|c| c
                == "systemctl --user disable --now runeshell.service omarchy-startmenu.service"),
        "missing disable both units in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "systemctl --user daemon-reload"),
        "missing daemon-reload in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "hyprctl reload"),
        "missing hyprctl reload in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "hyprctl configerrors"),
        "missing hyprctl configerrors in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "omarchy-restart-shell"),
        "missing omarchy-restart-shell in {calls:?}"
    );

    // 2. Fallback to `omarchy-shell shell rescanPlugins` when `omarchy-restart-shell` is absent,
    //    emptying a `bindings.lua` containing ONLY managed blocks, AND `--purge-config`.
    write_file(
        &sb.bindings_lua_path(),
        "\
-- runeshell: bindings start
o.rebind(\"SUPER + SPACE\", \"Start menu\", \"/local/runeshell ipc call shell toggle-launcher\")
-- runeshell: bindings end
",
    );
    fs::remove_file(sb.fake_bin.join("omarchy-restart-shell"))
        .expect("remove omarchy-restart-shell stub");
    sb.clear_log();

    let out_purge = sb.run_script("uninstall-local.sh", &["--purge-config"], None);
    assert!(
        out_purge.status.success(),
        "uninstall --purge-config failed: {}",
        String::from_utf8_lossy(&out_purge.stderr)
    );
    assert!(
        !sb.config_home.join("runeshell").exists(),
        "--purge-config should remove $XDG_CONFIG_HOME/runeshell"
    );
    assert_eq!(
        fs::read_to_string(sb.bindings_lua_path()).expect("read emptied bindings.lua"),
        ""
    );
    assert_eq!(file_mode(&sb.bindings_lua_path()), 0o644);
    let fallback_calls = sb.invocations();
    assert!(
        fallback_calls
            .iter()
            .any(|c| c == "omarchy-shell shell rescanPlugins"),
        "expected fallback to omarchy-shell shell rescanPlugins, got {fallback_calls:?}"
    );
}

#[test]
fn hyprctl_configerrors_fails_loudly_and_uninstall_still_restores_default_omarchy_bar() {
    let sb = TestSandbox::new();

    write_file(
        &sb.hypr_errors_file,
        "Config error in bindings.lua: invalid dispatcher on line 42\n",
    );

    let install_out = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        Some("test-hypr-sig"),
    );
    assert!(
        !install_out.status.success(),
        "install-local.sh must fail when hyprctl configerrors is non-empty"
    );
    let install_stderr = String::from_utf8_lossy(&install_out.stderr);
    assert!(
        install_stderr.contains("Hyprland config errors")
            && install_stderr.contains("invalid dispatcher on line 42"),
        "unexpected install stderr: {install_stderr}"
    );

    // Seed installed shell.json, legacy plugin, and bar-off toggle before uninstalling with
    // `hyprctl configerrors` active: uninstall MUST still restore Omarchy's default bar &
    // restart Omarchy shell so the user is never stranded without a bar, then exit non-zero.
    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "disabledPlugins": ["omarchy.bar", "omarchy.osd"],
            "bar": {
                "id": "local.runeshell-bar",
                "layout": {
                    "left": [{ "id": "local.omarchy-startmenu" }]
                }
            }
        }))
        .expect("serialize shell.json"),
    );
    let bar_placeholder = sb.config_home.join("omarchy/plugins/local.runeshell-bar");
    write_file(&bar_placeholder.join("manifest.json"), "{}\n");
    let legacy_plugin = sb
        .config_home
        .join("omarchy/plugins/local.omarchy-startmenu");
    write_file(&legacy_plugin.join("manifest.json"), "{}\n");
    write_file(&sb.bar_off_path(), "1\n");
    sb.clear_log();

    let uninstall_out = sb.run_script("uninstall-local.sh", &[], Some("test-hypr-sig"));
    assert!(
        !uninstall_out.status.success(),
        "uninstall-local.sh must exit non-zero when hyprctl configerrors is non-empty"
    );
    let uninstall_stderr = String::from_utf8_lossy(&uninstall_out.stderr);
    assert!(
        uninstall_stderr.contains("Hyprland config errors")
            && uninstall_stderr.contains("invalid dispatcher on line 42"),
        "unexpected uninstall stderr: {uninstall_stderr}"
    );

    // Despite the Hyprland error, the default Omarchy bar & shell MUST have been restored!
    let shell_val = sb.read_shell_json();
    assert!(shell_val["bar"].get("id").is_none());
    assert_eq!(shell_val["disabledPlugins"], json!(["omarchy.osd"]));
    assert_eq!(shell_val["bar"]["layout"]["left"][0]["id"], "omarchy.menu");
    assert!(!bar_placeholder.exists());
    assert!(!legacy_plugin.exists());
    assert!(!sb.bar_off_path().exists());
    assert!(
        sb.invocations()
            .iter()
            .any(|c| c == "omarchy-restart-shell"),
        "uninstall must still restart Omarchy shell on hyprctl configerrors, got: {:?}",
        sb.invocations()
    );
}

#[test]
fn install_and_uninstall_dedup_quickshell_plugins_idempotently_and_respect_user_disabled() {
    // 1. In `--keep-quickshell` mode, pre-existing user-disabled `felixzsh.key-visualizer` must NOT
    //    be re-enabled in `runeshellOwnedPlugins`, while `io.github.ilkaydnc.omargb` is owned.
    let sb = TestSandbox::new();
    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "disabledPlugins": [
                "omarchy.notifications",
                "felixzsh.key-visualizer",
                "omarchy.osd"
            ],
            "bar": {
                "position": "top",
                "layout": {
                    "right": [
                        { "id": "felixzsh.key-visualizer" },
                        { "id": "io.github.ilkaydnc.omargb" }
                    ]
                }
            }
        }))
        .expect("serialize initial shell.json"),
    );

    let out1 = sb.run_script(
        "install-local.sh",
        &[
            "--keep-quickshell",
            "--binary",
            sb.dummy_binary.to_str().expect("utf8 path"),
        ],
        None,
    );
    assert!(
        out1.status.success(),
        "install 1 failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );

    let shell_after_1 = sb.read_shell_json();
    assert_eq!(
        shell_after_1["disabledPlugins"],
        json!([
            "omarchy.notifications",
            "felixzsh.key-visualizer",
            "omarchy.osd",
            "io.github.ilkaydnc.omargb",
            "omarchy.image-picker"
        ])
    );
    assert_eq!(
        shell_after_1["runeshellOwnedPlugins"],
        json!(["io.github.ilkaydnc.omargb", "omarchy.image-picker"])
    );

    // Second install must be byte-for-byte idempotent.
    let raw_after_1 = fs::read_to_string(sb.shell_json_path()).expect("read shell.json 1");
    let out2 = sb.run_script(
        "install-local.sh",
        &[
            "--keep-quickshell",
            "--binary",
            sb.dummy_binary.to_str().expect("utf8 path"),
        ],
        None,
    );
    assert!(
        out2.status.success(),
        "install 2 failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert_eq!(
        fs::read_to_string(sb.shell_json_path()).expect("read shell.json 2"),
        raw_after_1
    );

    // Uninstall removes only RuneShell-owned plugins from `disabledPlugins` and deletes
    // `runeshellOwnedPlugins`, leaving user-disabled `felixzsh.key-visualizer` disabled.
    let uninst = sb.run_script("uninstall-local.sh", &[], None);
    assert!(
        uninst.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninst.stderr)
    );
    let shell_restored = sb.read_shell_json();
    assert!(shell_restored.get("runeshellOwnedPlugins").is_none());
    assert_eq!(
        shell_restored["disabledPlugins"],
        json!([
            "omarchy.notifications",
            "felixzsh.key-visualizer",
            "omarchy.osd"
        ])
    );

    // 2. Full install -> uninstall round-trip when neither plugin was user-disabled restores both
    //    for Quickshell while keeping unrelated `disabledPlugins`.
    let sb2 = TestSandbox::new();
    write_file(
        &sb2.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "disabledPlugins": ["omarchy.notifications", "omarchy.osd"],
            "bar": {
                "position": "top",
                "layout": {
                    "right": [
                        { "id": "felixzsh.key-visualizer" },
                        { "id": "io.github.ilkaydnc.omargb" }
                    ]
                }
            }
        }))
        .expect("serialize sb2 shell.json"),
    );

    let inst2 = sb2.run_script(
        "install-local.sh",
        &[
            "--keep-quickshell",
            "--binary",
            sb2.dummy_binary.to_str().expect("utf8 path"),
        ],
        None,
    );
    assert!(
        inst2.status.success(),
        "sb2 install failed: {}",
        String::from_utf8_lossy(&inst2.stderr)
    );
    let sb2_installed = sb2.read_shell_json();
    assert_eq!(
        sb2_installed["disabledPlugins"],
        json!([
            "omarchy.notifications",
            "omarchy.osd",
            "felixzsh.key-visualizer",
            "io.github.ilkaydnc.omargb",
            "omarchy.image-picker"
        ])
    );
    assert_eq!(
        sb2_installed["runeshellOwnedPlugins"],
        json!([
            "felixzsh.key-visualizer",
            "io.github.ilkaydnc.omargb",
            "omarchy.image-picker"
        ])
    );

    let uninst2 = sb2.run_script("uninstall-local.sh", &[], None);
    assert!(
        uninst2.status.success(),
        "sb2 uninstall failed: {}",
        String::from_utf8_lossy(&uninst2.stderr)
    );
    let sb2_restored = sb2.read_shell_json();
    assert!(sb2_restored.get("runeshellOwnedPlugins").is_none());
    assert_eq!(
        sb2_restored["disabledPlugins"],
        json!(["omarchy.notifications", "omarchy.osd"])
    );
}

#[test]
fn quickshell_free_shims_refuse_to_clobber_unmanaged_user_scripts_and_execute_systemctl() {
    let sb = TestSandbox::new();

    // 1. Seed an unmanaged user script at omarchy-launch-shell and an older managed shim at
    //    omarchy-restart-shell.
    let custom_launch = "#!/usr/bin/env bash\n# my custom launcher\necho custom\n";
    let launch_path = sb.bin_dir.join("omarchy-launch-shell");
    let restart_path = sb.bin_dir.join("omarchy-restart-shell");
    write_executable(&launch_path, custom_launch);
    write_executable(
        &restart_path,
        "#!/usr/bin/env bash\n# managed-by: runeshell\necho old managed version\n",
    );

    let install_out = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        install_out.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&install_out.stderr)
            .contains("refusing to overwrite unmanaged user script"),
        "expected warning on stderr when skipping unmanaged user shim, got: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    // Unmanaged launch script must be byte-for-byte preserved.
    assert_eq!(
        fs::read_to_string(&launch_path).expect("read custom launch script"),
        custom_launch
    );
    // Managed restart shim must have been upgraded.
    let updated_restart = fs::read_to_string(&restart_path).expect("read updated restart shim");
    assert!(updated_restart.contains("# managed-by: runeshell"));
    assert!(updated_restart.contains("systemctl --user restart runeshell.service"));

    // 2. Uninstall removes the managed restart shim while leaving the unmanaged launch script intact.
    let uninstall_out = sb.run_script("uninstall-local.sh", &[], None);
    assert!(
        uninstall_out.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall_out.stderr)
    );
    assert_eq!(
        fs::read_to_string(&launch_path).expect("custom launch script preserved"),
        custom_launch
    );
    assert!(
        !restart_path.exists(),
        "managed restart shim must be removed on uninstall"
    );

    // 3. On a clean sandbox, executing the installed shims invokes systemctl start / restart.
    let sb2 = TestSandbox::new();
    let inst2 = sb2.run_script(
        "install-local.sh",
        &["--binary", sb2.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(inst2.status.success());
    sb2.clear_log();

    let run_launch = sb2.run_installed_shim("omarchy-launch-shell");
    assert!(
        run_launch.status.success(),
        "omarchy-launch-shell shim failed: {}",
        String::from_utf8_lossy(&run_launch.stderr)
    );
    let run_restart = sb2.run_installed_shim("omarchy-restart-shell");
    assert!(
        run_restart.status.success(),
        "omarchy-restart-shell shim failed: {}",
        String::from_utf8_lossy(&run_restart.stderr)
    );

    assert_eq!(
        sb2.invocations(),
        vec![
            "systemctl --user start runeshell.service".to_owned(),
            "systemctl --user restart runeshell.service".to_owned(),
        ]
    );
}

#[test]
fn quickshell_free_roundtrip_removes_managed_shims_before_relaunching_stock_shell() {
    let sb = TestSandbox::new();

    let original_hypr = "\
-- User Hyprland config
require(\"hypr.bindings\")

-- [key-visualizer] capture hook
local kc_path = os.getenv(\"HOME\") .. \"/.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua\"
local kc_file = io.open(kc_path, \"r\")
if kc_file then kc_file:close(); dofile(kc_path) end
";
    let original_bindings = "\
-- Hokum sound & bt overrides
o.rebind(\"SUPER + CTRL + A\", \"Sound\", \"/home/user/.local/bin/hokum sound\")
o.rebind(\"SUPER + CTRL + B\", \"Bluetooth\", \"/home/user/.local/bin/hokum bt\")
";
    write_file(&sb.hyprland_lua_path(), original_hypr);
    write_file(&sb.bindings_lua_path(), original_bindings);
    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "bar": {
                "position": "top",
                "layout": {
                    "left": [{ "id": "local.omarchy-startmenu" }],
                    "right": [
                        { "id": "omarchy.network" },
                        { "id": "omarchy.agents", "providers": { "grok": { "enabled": false } } }
                    ]
                }
            },
            "plugins": [{ "id": "wmfeht.border-fx" }, { "id": "omakade.guide" }]
        }))
        .expect("serialize shell.json"),
    );

    // Install with bin_dir ahead of fake_bin in PATH (matches ~/.local/bin ahead of /usr/bin).
    let install_out = sb.run_script_with_bin_in_path(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        Some("test-hypr-sig"),
        true,
    );
    assert!(
        install_out.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    assert!(sb.bin_dir.join("omarchy-launch-shell").is_file());
    assert!(sb.bin_dir.join("omarchy-restart-shell").is_file());
    assert!(sb.key_visualizer_hook_path().is_file());
    let updated_hypr =
        fs::read_to_string(sb.hyprland_lua_path()).expect("read updated hyprland.lua");
    assert!(updated_hypr.contains("/.local/share/runeshell/hooks/key-visualizer.lua"));
    assert!(updated_hypr.contains("-- runeshell: path-precedence start"));
    assert!(updated_hypr.contains(&format!("local rs_bin = \"{}\"", sb.bin_dir.display())));

    // Uninstall with bin_dir STILL ahead of fake_bin in PATH: managed shims MUST be removed BEFORE
    // stock omarchy-restart-shell is called, so the stock stub runs (NOT the runeshell shim)!
    sb.clear_log();
    let uninstall_out =
        sb.run_script_with_bin_in_path("uninstall-local.sh", &[], Some("test-hypr-sig"), true);
    assert!(
        uninstall_out.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall_out.stderr)
    );
    assert!(!sb.bin_dir.join("omarchy-launch-shell").exists());
    assert!(!sb.bin_dir.join("omarchy-restart-shell").exists());
    assert!(!sb.key_visualizer_hook_path().exists());
    assert_eq!(
        fs::read_to_string(sb.hyprland_lua_path()).expect("read restored hyprland.lua"),
        original_hypr
    );
    assert_eq!(
        fs::read_to_string(sb.bindings_lua_path()).expect("read restored bindings.lua"),
        original_bindings
    );
    let restored_shell = sb.read_shell_json();
    assert_eq!(
        restored_shell["bar"]["layout"]["left"][0]["id"],
        "omarchy.menu"
    );
    assert_eq!(
        restored_shell["bar"]["layout"]["right"],
        json!([
            { "id": "omarchy.network" },
            { "id": "omarchy.audio" },
            { "id": "omarchy.bluetooth" },
            { "id": "omarchy.notifications" },
            { "id": "omarchy.agents", "providers": { "grok": { "enabled": false } } }
        ])
    );

    let calls = sb.invocations();
    assert!(
        calls.iter().any(|c| c == "omarchy-restart-shell"),
        "expected stock omarchy-restart-shell to run after removing managed shim, got {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c == "systemctl --user restart runeshell.service"),
        "uninstall must NOT accidentally invoke its own managed omarchy-restart-shell shim: {calls:?}"
    );

    // Fallback check: when omarchy-restart-shell is absent and omarchy-shell fails (Quickshell not
    // running), uninstall falls back to launching stock omarchy-launch-shell.
    fs::remove_file(sb.fake_bin.join("omarchy-restart-shell"))
        .expect("remove omarchy-restart-shell stub");
    write_executable(
        &sb.fake_bin.join("omarchy-shell"),
        "#!/usr/bin/env bash\nexit 1\n",
    );
    sb.clear_log();
    let fallback_out = sb.run_script("uninstall-local.sh", &[], None);
    assert!(fallback_out.status.success());

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if sb.invocations().iter().any(|c| c == "omarchy-launch-shell") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        sb.invocations().iter().any(|c| c == "omarchy-launch-shell"),
        "expected fallback to stock omarchy-launch-shell when omarchy-restart-shell is absent and omarchy-shell fails, got {:?}",
        sb.invocations()
    );
}

#[test]
fn keep_quickshell_flag_switches_back_from_quickshell_free_and_preserves_coexistence() {
    let sb = TestSandbox::new();
    let base_hypr = "\
require(\"default.hypr.omarchy\")
require(\"hypr.bindings\")
";
    write_file(&sb.hyprland_lua_path(), base_hypr);

    // First run default Quickshell-free install (creates managed shims, PATH-precedence block,
    // and Quickshell-free A/B/V/X/ALT+SPACE bindings).
    let out_free = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(out_free.status.success());
    assert!(sb.bin_dir.join("omarchy-launch-shell").is_file());
    assert!(sb.bin_dir.join("omarchy-restart-shell").is_file());
    assert!(
        fs::read_to_string(sb.hyprland_lua_path())
            .expect("read hyprland.lua after free install")
            .contains("-- runeshell: path-precedence start")
    );
    let free_bindings =
        fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua after free install");
    assert!(free_bindings.contains("SUPER + CTRL + A"));
    assert!(free_bindings.contains("SUPER + CTRL + B"));
    assert!(free_bindings.contains("SUPER + CTRL + V"));
    assert!(free_bindings.contains("SUPER + CTRL + X"));

    // Now re-run with `--keep-quickshell` (with bin_dir first in PATH!): managed shims and
    // PATH-precedence block must be removed, stock `omarchy-restart-shell` must run,
    // `local.runeshell-bar` must be installed, and `bindings.lua` must NOT bind A/B/V/X to
    // `runeshell.*` while Quickshell owns the socket.
    sb.clear_log();
    let out_keep = sb.run_script_with_bin_in_path(
        "install-local.sh",
        &[
            "--keep-quickshell",
            "--binary",
            sb.dummy_binary.to_str().expect("utf8 path"),
        ],
        None,
        true,
    );
    assert!(
        out_keep.status.success(),
        "install --keep-quickshell failed: {}",
        String::from_utf8_lossy(&out_keep.stderr)
    );

    assert!(!sb.bin_dir.join("omarchy-launch-shell").exists());
    assert!(!sb.bin_dir.join("omarchy-restart-shell").exists());
    let bar_plugin_dir = sb.config_home.join("omarchy/plugins/local.runeshell-bar");
    assert!(bar_plugin_dir.join("manifest.json").is_file());
    assert!(bar_plugin_dir.join("Bar.qml").is_file());
    assert_eq!(sb.read_shell_json()["bar"]["id"], "local.runeshell-bar");
    assert!(sb.key_visualizer_hook_path().is_file());

    // PATH-precedence block must be stripped in `--keep-quickshell` mode.
    assert_eq!(
        fs::read_to_string(sb.hyprland_lua_path())
            .expect("read hyprland.lua after --keep-quickshell"),
        base_hypr
    );

    // Bindings in `--keep-quickshell` mode keep ONLY Start Menu + theme/background pickers.
    let keep_bindings = fs::read_to_string(sb.bindings_lua_path())
        .expect("read bindings.lua after --keep-quickshell");
    assert!(keep_bindings.contains("SUPER + SPACE"));
    assert!(keep_bindings.contains("SUPER + CTRL + T"));
    assert!(keep_bindings.contains("SUPER + SHIFT + CTRL + SPACE"));
    assert!(keep_bindings.contains("SUPER + CTRL + W"));
    assert!(keep_bindings.contains("SUPER + CTRL + SPACE"));
    for forbidden in [
        "SUPER + ALT + SPACE",
        "SUPER + CTRL + A",
        "SUPER + CTRL + B",
        "SUPER + CTRL + D",
        "SUPER + CTRL + E",
        "SUPER + CTRL + N",
        "SUPER + CTRL + P",
        "SUPER + CTRL + R",
        "SUPER + CTRL + V",
        "SUPER + CTRL + X",
        "SUPER + K",
        "SUPER + ESCAPE",
        "XF86AudioRaiseVolume",
        "runeshell.audio",
        "runeshell.bluetooth",
        "runeshell.clipboard",
        "runeshell.emojis",
        "runeshell.reminders",
        "runeshell.agents",
        "runeshell.notifications",
        "omarchy-shell notifications",
        "togglePanelAt",
    ] {
        assert!(
            !keep_bindings.contains(forbidden),
            "`--keep-quickshell` bindings.lua must not contain `{forbidden}`:\n{keep_bindings}"
        );
    }

    let calls = sb.invocations();
    let pos_restart_omarchy = calls
        .iter()
        .position(|c| c == "omarchy-restart-shell")
        .unwrap_or_else(|| panic!("missing stock omarchy-restart-shell in {calls:?}"));
    let pos_restart_runeshell = calls
        .iter()
        .position(|c| c == "systemctl --user restart runeshell.service")
        .unwrap_or_else(|| panic!("missing restart runeshell.service in {calls:?}"));
    assert!(pos_restart_omarchy < pos_restart_runeshell);
    assert!(!calls.iter().any(|c| c.starts_with("pkill")));
    assert!(!calls.iter().any(|c| c.starts_with("quickshell")));
}

#[test]
fn quickshell_free_cutover_waits_for_quickshell_exit_and_compat_socket_close_before_restart() {
    let sb = TestSandbox::new();
    let runtime_dir = sb._temp.path().join("runtime");
    fs::create_dir_all(&runtime_dir).expect("create runtime dir");
    let wayland_display = "wayland-test-cutover";

    // Derive exact `omarchy-shell-<md5[:16]>.sock` path matching `/usr/bin/omarchy-shell`.
    let md5_out = Command::new("md5sum")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.as_mut().expect("md5sum stdin").write_all(
                format!("{}/shell\n{wayland_display}", sb.omarchy_path.display()).as_bytes(),
            )?;
            child.wait_with_output()
        })
        .expect("compute md5sum");
    assert!(md5_out.status.success());
    let hash_hex = String::from_utf8(md5_out.stdout).expect("utf8 md5sum");
    let sock_path = runtime_dir.join(format!("omarchy-shell-{}.sock", &hash_hex[..16]));
    let listener = UnixListener::bind(&sock_path).expect("bind mock omarchy-shell compat socket");

    // Stub `pgrep` to report `omarchy-launch-shell` alive on the first probe, then gone.
    let pgrep_counter = sb._temp.path().join("pgrep-count");
    let log = sb.log_file.display();
    write_executable(
        &sb.fake_bin.join("pgrep"),
        &format!(
            "#!/usr/bin/env bash\n\
             if [[ \"$*\" == *'/omarchy-launch-shell$'* ]]; then\n\
               if [[ ! -f '{cnt}' ]]; then\n\
                 touch '{cnt}'\n\
                 printf 'pgrep-launch-alive\\n' >> '{log}'\n\
                 exit 0\n\
               fi\n\
               printf 'pgrep-launch-gone\\n' >> '{log}'\n\
             fi\n\
             exit 1\n",
            cnt = pgrep_counter.display(),
        ),
    );

    // Stub `quickshell`: on `list`, report `$omarchy_path/shell/shell.qml` alive on first probe,
    // then `[]` on subsequent probes.
    let qs_counter = sb._temp.path().join("qs-list-count");
    let shell_qml = format!("{}/shell/shell.qml", sb.omarchy_path.display());
    write_executable(
        &sb.fake_bin.join("quickshell"),
        &format!(
            "#!/usr/bin/env bash\n\
             printf 'quickshell %s\\n' \"$*\" >> '{log}'\n\
             if [[ \"${{1:-}}\" == \"list\" ]]; then\n\
               if [[ ! -f '{cnt}' ]]; then\n\
                 touch '{cnt}'\n\
                 printf 'qs-list-alive\\n' >> '{log}'\n\
                 printf '[{{\"pid\":4242,\"config_path\":\"{shell_qml}\"}}]\\n'\n\
               else\n\
                 printf 'qs-list-gone\\n' >> '{log}'\n\
                 printf '[]\\n'\n\
               fi\n\
             fi\n\
             exit 0\n",
            cnt = qs_counter.display(),
        ),
    );

    // Hold the compat UNIX socket open briefly, log right before closing it (race-free: the
    // script's wait loop cannot exit while `listener` is still bound and accepting), then drop.
    let log_for_thread = sb.log_file.clone();
    let close_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(350));
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_for_thread)
            .expect("open log file for socket-closing marker");
        writeln!(f, "compat-socket-closing").expect("write socket-closing marker");
        f.flush().expect("flush log");
        drop(listener);
    });

    let out = sb.run_script_with_env(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
        false,
        &[
            ("XDG_RUNTIME_DIR", runtime_dir.to_str().expect("utf8 path")),
            ("WAYLAND_DISPLAY", wayland_display),
        ],
    );
    close_thread.join().expect("join socket-closing thread");
    assert!(
        out.status.success(),
        "install-local.sh failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let calls = sb.invocations();
    let pos_pgrep_alive = calls
        .iter()
        .position(|c| c == "pgrep-launch-alive")
        .unwrap_or_else(|| panic!("expected pgrep-launch-alive in {calls:?}"));
    let pos_qs_alive = calls
        .iter()
        .position(|c| c == "qs-list-alive")
        .unwrap_or_else(|| panic!("expected qs-list-alive in {calls:?}"));
    let pos_sock_closing = calls
        .iter()
        .position(|c| c == "compat-socket-closing")
        .unwrap_or_else(|| panic!("expected compat-socket-closing in {calls:?}"));
    let pos_restart = calls
        .iter()
        .position(|c| c == "systemctl --user restart runeshell.service")
        .unwrap_or_else(|| panic!("expected restart runeshell.service in {calls:?}"));

    assert!(
        pos_pgrep_alive < pos_qs_alive
            && pos_qs_alive < pos_sock_closing
            && pos_sock_closing < pos_restart,
        "wait loop must wait for supervisor exit, quickshell exit, and compat socket close BEFORE restarting runeshell.service; calls: {calls:?}"
    );
}

#[test]
fn omarchy_restart_shell_shim_refuses_when_session_locked_and_allows_unlocked_or_failsafe() {
    let sb = TestSandbox::new();
    let inst = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(inst.status.success());

    let locked_flag = sb._temp.path().join("session-locked");
    let lock_status_file = sb._temp.path().join("lock-status.json");
    write_executable(
        &sb.fake_bin.join("omarchy-hyprland-session-locked"),
        &format!(
            "#!/usr/bin/env bash\n[[ -f '{}' ]]\n",
            locked_flag.display()
        ),
    );
    write_executable(
        &sb.fake_bin.join("omarchy-shell"),
        &format!(
            "#!/usr/bin/env bash\n\
             if [[ \"${{1:-}}\" == \"lock\" && \"${{2:-}}\" == \"status\" && -f '{status}' ]]; then\n\
               cat '{status}'\n\
               exit 0\n\
             fi\n\
             exit 1\n",
            status = lock_status_file.display(),
        ),
    );

    // 1. Locked session with `.secure == true` -> MUST refuse (exit 1) and NOT restart runeshell.
    write_file(&locked_flag, "1\n");
    write_file(&lock_status_file, r#"{"secure":true,"requested":false}"#);
    sb.clear_log();
    let locked_secure = sb.run_installed_shim("omarchy-restart-shell");
    assert!(
        !locked_secure.status.success(),
        "omarchy-restart-shell shim must fail when session is securely locked"
    );
    assert!(
        String::from_utf8_lossy(&locked_secure.stderr)
            .contains("Refusing to restart Omarchy shell while the session is locked."),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&locked_secure.stderr)
    );
    assert!(
        sb.invocations().is_empty(),
        "must not invoke systemctl when locked: {:?}",
        sb.invocations()
    );

    // 2. Locked session with `.requested == true` -> MUST also refuse (exit 1).
    write_file(&lock_status_file, r#"{"secure":false,"requested":true}"#);
    sb.clear_log();
    let locked_requested = sb.run_installed_shim("omarchy-restart-shell");
    assert!(!locked_requested.status.success());
    assert!(sb.invocations().is_empty());

    // 3. Session behind failsafe with no active lock client (`.secure == false && .requested == false`)
    //    -> MUST allow restart for failsafe recovery.
    write_file(&lock_status_file, r#"{"secure":false,"requested":false}"#);
    sb.clear_log();
    let failsafe_out = sb.run_installed_shim("omarchy-restart-shell");
    assert!(
        failsafe_out.status.success(),
        "expected failsafe recovery restart to succeed: {}",
        String::from_utf8_lossy(&failsafe_out.stderr)
    );
    assert_eq!(
        sb.invocations(),
        vec!["systemctl --user restart runeshell.service".to_owned()]
    );

    // 4. Unlocked session -> proceeds normally.
    fs::remove_file(&locked_flag).expect("clear locked flag");
    sb.clear_log();
    let unlocked_out = sb.run_installed_shim("omarchy-restart-shell");
    assert!(unlocked_out.status.success());
    assert_eq!(
        sb.invocations(),
        vec!["systemctl --user restart runeshell.service".to_owned()]
    );
}

#[test]
fn render_systemd_unit_handles_section_boundaries_and_commented_directives() {
    let script = repo_root().join("scripts/install-local.sh");
    let script_src = fs::read_to_string(&script).expect("read install-local.sh");
    let fn_start = script_src
        .find("render_systemd_unit() {")
        .expect("find render_systemd_unit definition");
    let fn_body = &script_src[fn_start..];
    let fn_end = fn_body
        .find("\n}\n")
        .map(|idx| idx + 3)
        .expect("find end of render_systemd_unit");
    let fn_def = &fn_body[..fn_end];

    let temp = tempfile::tempdir().expect("tempdir");

    let run_render = |name: &str, template: &str| -> String {
        let tpl_path = temp.path().join(name);
        write_file(&tpl_path, template);
        let cmd_str =
            format!("{fn_def}\nrender_systemd_unit \"$1\" \"/bin/runeshell\" \"/share/ext\"\n");
        let out = Command::new("/usr/bin/env")
            .args(["bash", "-euo", "pipefail", "-c", &cmd_str, "--"])
            .arg(&tpl_path)
            .output()
            .expect("run render_systemd_unit");
        assert!(
            out.status.success(),
            "render_systemd_unit failed for {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf8 stdout")
    };

    // 1. Commented MALLOC_ARENA_MAX / MALLOC_MMAP_THRESHOLD_ in [Service] without
    //    RUNESHELL_EXTENSIONS_DIR must still inject both active malloc directives inside
    //    [Service] (before [Install]) and never inject legacy RUNESHELL_HOKUM_CONFIG_HOME.
    let out1 = run_render(
        "commented.service",
        "\
[Unit]
Description=Test

[Service]
ExecStart=\"@BIN@\" daemon
# Environment=MALLOC_ARENA_MAX=2
; Environment=MALLOC_ARENA_MAX=2
# Environment=MALLOC_MMAP_THRESHOLD_=131072

[Install]
WantedBy=graphical-session.target
",
    );
    let pos_service = out1.find("[Service]").expect("[Service]");
    let pos_malloc = out1
        .find("\nEnvironment=MALLOC_ARENA_MAX=2\n")
        .expect("active MALLOC_ARENA_MAX inserted");
    let pos_mmap = out1
        .find("\nEnvironment=MALLOC_MMAP_THRESHOLD_=131072\n")
        .expect("active MALLOC_MMAP_THRESHOLD_ inserted");
    let pos_install = out1.find("[Install]").expect("[Install]");
    assert!(
        !out1.contains("RUNESHELL_HOKUM_CONFIG_HOME"),
        "must never inject RUNESHELL_HOKUM_CONFIG_HOME:\n{out1}"
    );
    assert!(
        pos_service < pos_malloc && pos_malloc < pos_mmap && pos_mmap < pos_install,
        "must insert inside [Service] before [Install]:\n{out1}"
    );

    // 2. [Service] at EOF (no [Install]) inserts inside [Service] at EOF.
    let out2 = run_render(
        "eof_service.service",
        "\
[Unit]
Description=Test

[Service]
ExecStart=\"@BIN@\" daemon
",
    );
    assert!(
        out2.ends_with(
            "Environment=MALLOC_ARENA_MAX=2\nEnvironment=MALLOC_MMAP_THRESHOLD_=131072\n"
        ),
        "expected directives appended at EOF inside [Service]:\n{out2}"
    );
    assert!(!out2.contains("RUNESHELL_HOKUM_CONFIG_HOME"));

    // 3. Existing active directives inside [Service] are never duplicated.
    let out3 = run_render(
        "already_present.service",
        "\
[Service]
Environment=\"RUNESHELL_EXTENSIONS_DIR=@EXTENSIONS_DIR@\"
Environment=MALLOC_ARENA_MAX=2
Environment=MALLOC_MMAP_THRESHOLD_=131072

[Install]
WantedBy=graphical-session.target
",
    );
    assert!(!out3.contains("RUNESHELL_HOKUM_CONFIG_HOME"));
    assert_eq!(
        out3.matches("MALLOC_ARENA_MAX=").count(),
        1,
        "must not duplicate active MALLOC_ARENA_MAX:\n{out3}"
    );
    assert_eq!(
        out3.matches("MALLOC_MMAP_THRESHOLD_=").count(),
        1,
        "must not duplicate active MALLOC_MMAP_THRESHOLD_:\n{out3}"
    );
}

#[test]
fn quickshell_instance_alive_escapes_shell_dir_without_gawk_errors() {
    let sb = TestSandbox::new();
    let out = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        out.status.success(),
        "install-local.sh failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.trim().is_empty(),
        "expected clean stderr from install-local.sh (no gawk/regex errors), got:\n{stderr}"
    );
    assert!(
        sb.invocations().iter().any(|line| {
            line.starts_with("pgrep -f quickshell.*") && line.contains("/omarchy-share/shell")
        }),
        "expected quickshell_instance_alive to run pgrep with escaped shell_dir, got: {:?}",
        sb.invocations()
    );
}

#[test]
fn hokum_cutover_masks_idempotently_swaps_dbus_activation_and_restores_on_uninstall() {
    let sb = TestSandbox::new();

    // Stateful systemctl stub tracking hokum.service state (`enabled` -> `masked` -> `disabled` -> `enabled`).
    let state_file = sb._temp.path().join("hokum-unit-state");
    write_file(&state_file, "enabled");
    let log = sb.log_file.display();
    write_executable(
        &sb.fake_bin.join("systemctl"),
        &format!(
            "#!/usr/bin/env bash\n\
             printf 'systemctl %s\\n' \"$*\" >> '{log}'\n\
             if [[ \"${{1:-}}\" == \"--user\" && \"${{2:-}}\" == \"is-enabled\" && \"${{3:-}}\" == \"hokum.service\" ]]; then\n\
               st=\"$(cat '{st}')\"\n\
               printf '%s\\n' \"$st\"\n\
               [[ \"$st\" == \"enabled\" ]] && exit 0 || exit 1\n\
             elif [[ \"${{1:-}}\" == \"--user\" && \"${{2:-}}\" == \"mask\" && \"${{3:-}}\" == \"hokum.service\" ]]; then\n\
               printf 'masked' > '{st}'\n\
             elif [[ \"${{1:-}}\" == \"--user\" && \"${{2:-}}\" == \"unmask\" && \"${{3:-}}\" == \"hokum.service\" ]]; then\n\
               printf 'disabled' > '{st}'\n\
             elif [[ \"${{1:-}}\" == \"--user\" && \"${{2:-}}\" == \"enable\" && \"$*\" == *\"hokum.service\"* ]]; then\n\
               printf 'enabled' > '{st}'\n\
             fi\n\
             exit 0\n",
            st = state_file.display(),
        ),
    );

    // Seed user Hokum config (must NEVER be modified or deleted by install or uninstall --purge-config)
    let hokum_config = sb.config_home.join("hokum/config.kdl");
    let hokum_theme = sb.config_home.join("hokum/themes/strata.kdl");
    let hokum_config_body = "// user hokum config\ntheme \"strata\"\n";
    let hokum_theme_body = "// user strata theme\n";
    write_file(&hokum_config, hokum_config_body);
    write_file(&hokum_theme, hokum_theme_body);

    // Seed pre-existing Hokum D-Bus activation file and original user Hokum bindings.
    let hokum_dbus = sb
        .data_home
        .join("dbus-1/services/app.hokum.Notifications.service");
    let hokum_dbus_bak = sb
        .data_home
        .join("dbus-1/services/app.hokum.Notifications.service.runeshell-bak");
    let runeshell_dbus = sb
        .data_home
        .join("dbus-1/services/org.runeshell.Notifications.service");
    let hokum_dbus_body = "[D-BUS Service]\nName=org.freedesktop.Notifications\nExec=/home/u/.local/bin/hokum service\nSystemdService=hokum.service\n";
    write_file(&hokum_dbus, hokum_dbus_body);

    let orig_bindings = "\
-- User Hokum notification bindings
o.rebind(\"SUPER + comma\", \"Hokum act\", \"/home/u/.local/bin/hokum invoke\")
o.rebind(\"SUPER + CTRL + comma\", \"Hokum center\", \"/home/u/.local/bin/hokum notifications\")
";
    write_file(&sb.bindings_lua_path(), orig_bindings);

    // 1. First install: records `hokum-was-enabled`, stops/disables/masks hokum.service before
    //    starting runeshell.service, backs up app.hokum.Notifications.service, installs managed
    //    org.runeshell.Notifications.service, and produces zero stderr.
    let out1 = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        out1.status.success(),
        "install 1 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out1.stderr).trim().is_empty(),
        "expected zero stderr on clean install, got:\n{}",
        String::from_utf8_lossy(&out1.stderr)
    );

    let marker = sb.state_home.join("runeshell/hokum-was-enabled");
    assert!(
        marker.is_file(),
        "expected hokum-was-enabled marker to be recorded"
    );
    assert_eq!(file_mode(&marker), 0o644);
    assert!(!hokum_dbus.exists(), "Hokum D-Bus service should be moved");
    assert_eq!(
        fs::read_to_string(&hokum_dbus_bak).expect("read hokum dbus backup"),
        hokum_dbus_body
    );
    assert!(runeshell_dbus.is_file());
    assert_eq!(file_mode(&runeshell_dbus), 0o644);
    let rs_dbus_text = fs::read_to_string(&runeshell_dbus).expect("read runeshell dbus service");
    assert!(rs_dbus_text.contains("# managed-by: runeshell"));
    assert!(rs_dbus_text.contains("Name=org.freedesktop.Notifications"));
    assert!(rs_dbus_text.contains(&format!(
        "Exec={} daemon",
        sb.bin_dir.join("runeshell").display()
    )));
    assert!(rs_dbus_text.contains("SystemdService=runeshell.service"));

    let calls1 = sb.invocations();
    let pos_stop = calls1
        .iter()
        .position(|c| c == "systemctl --user stop hokum.service")
        .unwrap_or_else(|| panic!("missing stop hokum.service in {calls1:?}"));
    let pos_disable = calls1
        .iter()
        .position(|c| c == "systemctl --user disable hokum.service")
        .unwrap_or_else(|| panic!("missing disable hokum.service in {calls1:?}"));
    let pos_mask = calls1
        .iter()
        .position(|c| c == "systemctl --user mask hokum.service")
        .unwrap_or_else(|| panic!("missing mask hokum.service in {calls1:?}"));
    let pos_restart = calls1
        .iter()
        .position(|c| c == "systemctl --user restart runeshell.service")
        .unwrap_or_else(|| panic!("missing restart runeshell.service in {calls1:?}"));
    assert!(
        pos_stop < pos_disable && pos_disable < pos_mask && pos_mask < pos_restart,
        "hokum.service must be stopped, disabled, and masked before runeshell.service starts: {calls1:?}"
    );

    // 2. Second install while hokum.service is already `masked`: marker, backup, and managed
    //    D-Bus file remain intact and idempotent.
    let marker_before = fs::read_to_string(&marker).expect("read marker 1");
    let out2 = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        out2.status.success(),
        "install 2 failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out2.stderr).trim().is_empty(),
        "expected zero stderr on idempotent re-install, got:\n{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert_eq!(
        fs::read_to_string(&marker).expect("read marker 2"),
        marker_before,
        "re-running install while hokum.service is masked must preserve hokum-was-enabled marker"
    );
    assert_eq!(
        fs::read_to_string(&hokum_dbus_bak).expect("read hokum dbus backup 2"),
        hokum_dbus_body
    );
    assert_eq!(
        fs::read_to_string(&runeshell_dbus).expect("read runeshell dbus service 2"),
        rs_dbus_text
    );

    // 2b. If a Hokum upgrade recreates app.hokum.Notifications.service while `.runeshell-bak`
    //     already exists, re-running install removes the duplicate while preserving the original
    //     `.runeshell-bak` untouched so D-Bus never sees duplicate org.freedesktop.Notifications.
    write_file(
        &hokum_dbus,
        "[D-BUS Service]\nName=org.freedesktop.Notifications\nExec=/upgraded/hokum service\n",
    );
    let out2b = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        out2b.status.success(),
        "install 2b failed: {}",
        String::from_utf8_lossy(&out2b.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out2b.stderr).trim().is_empty(),
        "expected zero stderr when removing duplicate Hokum D-Bus service, got:\n{}",
        String::from_utf8_lossy(&out2b.stderr)
    );
    assert!(
        !hokum_dbus.exists(),
        "duplicate app.hokum.Notifications.service must be removed when .runeshell-bak already exists"
    );
    assert_eq!(
        fs::read_to_string(&hokum_dbus_bak).expect("read preserved hokum dbus backup"),
        hokum_dbus_body,
        "existing app.hokum.Notifications.service.runeshell-bak must be preserved untouched"
    );

    // 3. Uninstall (even with --purge-config): removes managed D-Bus file, restores
    //    app.hokum.Notifications.service, unmasks & re-enables hokum.service, restores user
    //    Hokum bindings, and NEVER touches ~/.config/hokum/.
    sb.clear_log();
    let uninst = sb.run_script("uninstall-local.sh", &["--purge-config"], None);
    assert!(
        uninst.status.success(),
        "uninstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&uninst.stdout),
        String::from_utf8_lossy(&uninst.stderr)
    );
    assert!(
        !runeshell_dbus.exists(),
        "managed org.runeshell.Notifications.service must be removed on uninstall"
    );
    assert!(
        !hokum_dbus_bak.exists(),
        "hokum D-Bus backup file should be moved back"
    );
    assert_eq!(
        fs::read_to_string(&hokum_dbus).expect("read restored hokum dbus service"),
        hokum_dbus_body
    );
    assert!(!marker.exists(), "state dir & marker removed on uninstall");
    assert_eq!(
        fs::read_to_string(&hokum_config).expect("read hokum config after purge"),
        hokum_config_body,
        "uninstall --purge-config must NEVER mutate ~/.config/hokum/config.kdl"
    );
    assert_eq!(
        fs::read_to_string(&hokum_theme).expect("read hokum theme after purge"),
        hokum_theme_body,
        "uninstall --purge-config must NEVER mutate ~/.config/hokum/themes/strata.kdl"
    );
    assert_eq!(
        fs::read_to_string(sb.bindings_lua_path()).expect("read restored bindings.lua"),
        orig_bindings
    );

    let ucalls = sb.invocations();
    let pos_disable_rs = ucalls
        .iter()
        .position(|c| {
            c == "systemctl --user disable --now runeshell.service omarchy-startmenu.service"
        })
        .unwrap_or_else(|| panic!("missing disable runeshell in {ucalls:?}"));
    let pos_unmask = ucalls
        .iter()
        .position(|c| c == "systemctl --user unmask hokum.service")
        .unwrap_or_else(|| panic!("missing unmask hokum.service in {ucalls:?}"));
    let pos_reenable = ucalls
        .iter()
        .position(|c| c == "systemctl --user enable --now hokum.service")
        .unwrap_or_else(|| panic!("missing enable --now hokum.service in {ucalls:?}"));
    assert!(
        pos_disable_rs < pos_unmask && pos_unmask < pos_reenable,
        "uninstall must stop runeshell -> unmask hokum -> enable --now hokum: {ucalls:?}"
    );

    // 4. When hokum.service was NOT previously enabled (`disabled`), install must NOT create
    //    `hokum-was-enabled`, and uninstall must unmask WITHOUT running `enable --now hokum.service`.
    write_file(&state_file, "disabled");
    let inst_disabled = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(inst_disabled.status.success());
    assert!(
        !marker.exists(),
        "hokum-was-enabled must not be created when hokum.service was disabled"
    );

    sb.clear_log();
    let uninst_disabled = sb.run_script("uninstall-local.sh", &[], None);
    assert!(uninst_disabled.status.success());
    let ucalls2 = sb.invocations();
    assert!(
        ucalls2
            .iter()
            .any(|c| c == "systemctl --user unmask hokum.service"),
        "expected unmask hokum.service in {ucalls2:?}"
    );
    assert!(
        !ucalls2
            .iter()
            .any(|c| c == "systemctl --user enable --now hokum.service"),
        "must not re-enable hokum.service when it was not previously enabled: {ucalls2:?}"
    );

    // 5. Unmanaged org.runeshell.Notifications.service (missing `# managed-by: runeshell`) is
    //    neither clobbered on install nor removed on uninstall.
    let custom_dbus = "[D-BUS Service]\nName=org.freedesktop.Notifications\nExec=/custom/bin\n";
    write_file(&runeshell_dbus, custom_dbus);
    let inst_unmanaged = sb.run_script(
        "install-local.sh",
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(inst_unmanaged.status.success());
    assert_eq!(
        fs::read_to_string(&runeshell_dbus).expect("read unmanaged dbus after install"),
        custom_dbus
    );
    let uninst_unmanaged = sb.run_script("uninstall-local.sh", &[], None);
    assert!(uninst_unmanaged.status.success());
    assert_eq!(
        fs::read_to_string(&runeshell_dbus).expect("read unmanaged dbus after uninstall"),
        custom_dbus
    );
}

#[test]
fn notifications_bell_auto_insert_rename_dedup_and_tray_hokum_pruning() {
    // 1. Existing `omarchy.notifications` in `centerEnd` with custom config is renamed in place
    //    and NOT duplicated into `bar.layout.right`; `"hokum"` is pruned from tray pinned list.
    let sb1 = TestSandbox::new();
    write_file(
        &sb1.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "disabledPlugins": ["omarchy.notifications", "omarchy.osd"],
            "pluginSettings": {
                "omarchy.tray": {
                    "pinned": ["hokum", "nm-applet", "hokum"]
                }
            },
            "bar": {
                "layout": {
                    "centerEnd": [
                        { "id": "omarchy.notifications", "showUnreadCount": true }
                    ],
                    "right": [
                        { "id": "omarchy.network" },
                        { "id": "omarchy.power" }
                    ]
                }
            }
        }))
        .expect("serialize sb1 shell.json"),
    );

    let out1 = sb1.run_script(
        "install-local.sh",
        &["--binary", sb1.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        out1.status.success(),
        "sb1 install failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(String::from_utf8_lossy(&out1.stderr).trim().is_empty());

    let val1 = sb1.read_shell_json();
    assert_eq!(val1["disabledPlugins"], json!(["omarchy.osd"]));
    assert_eq!(
        val1["pluginSettings"]["omarchy.tray"]["pinned"],
        json!(["nm-applet"])
    );
    assert_eq!(
        val1["bar"]["layout"]["centerEnd"],
        json!([{ "id": "runeshell.notifications", "showUnreadCount": true }])
    );
    assert_eq!(
        val1["bar"]["layout"]["right"],
        json!([
            { "id": "omarchy.network" },
            { "id": "runeshell.audio" },
            { "id": "runeshell.bluetooth" },
            { "id": "omarchy.power" }
        ])
    );

    // Re-running install must remain byte-for-byte identical without duplicating notifications.
    let raw1 = fs::read_to_string(sb1.shell_json_path()).expect("read sb1 shell.json 1");
    let out1b = sb1.run_script(
        "install-local.sh",
        &["--binary", sb1.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(out1b.status.success());
    assert_eq!(
        fs::read_to_string(sb1.shell_json_path()).expect("read sb1 shell.json 2"),
        raw1
    );

    // 2. When `runeshell.audio` and `runeshell.bluetooth` live in `left` (not `right`),
    //    `runeshell.notifications` is inserted right before `omarchy.indicators` in `right`.
    let sb2 = TestSandbox::new();
    write_file(
        &sb2.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "bar": {
                "layout": {
                    "left": [
                        { "id": "runeshell.audio" },
                        { "id": "runeshell.bluetooth" }
                    ],
                    "right": [
                        { "id": "omarchy.network" },
                        { "id": "omarchy.indicators" },
                        { "id": "omarchy.power" }
                    ]
                }
            }
        }))
        .expect("serialize sb2 shell.json"),
    );

    let out2 = sb2.run_script(
        "install-local.sh",
        &["--binary", sb2.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(out2.status.success());
    assert_eq!(
        sb2.read_shell_json()["bar"]["layout"]["right"],
        json!([
            { "id": "omarchy.network" },
            { "id": "runeshell.notifications" },
            { "id": "omarchy.indicators" },
            { "id": "omarchy.power" }
        ])
    );

    // 3. In `--keep-quickshell` mode, when `omarchy.notifications` was NOT previously disabled,
    //    it is tracked in `runeshellOwnedPlugins` + `disabledPlugins` and restored on uninstall.
    let sb3 = TestSandbox::new();
    write_file(
        &sb3.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "disabledPlugins": ["omarchy.osd"],
            "bar": { "layout": { "right": [{ "id": "omarchy.notifications" }] } }
        }))
        .expect("serialize sb3 shell.json"),
    );

    let out3 = sb3.run_script(
        "install-local.sh",
        &[
            "--keep-quickshell",
            "--binary",
            sb3.dummy_binary.to_str().expect("utf8 path"),
        ],
        None,
    );
    assert!(out3.status.success());
    let val3 = sb3.read_shell_json();
    assert!(
        val3["runeshellOwnedPlugins"]
            .as_array()
            .expect("owned array")
            .iter()
            .any(|v| v == "omarchy.notifications"),
        "expected omarchy.notifications in runeshellOwnedPlugins: {val3}"
    );
    assert!(
        val3["disabledPlugins"]
            .as_array()
            .expect("disabled array")
            .iter()
            .any(|v| v == "omarchy.notifications"),
        "expected omarchy.notifications in disabledPlugins: {val3}"
    );

    let uninst3 = sb3.run_script("uninstall-local.sh", &[], None);
    assert!(uninst3.status.success());
    assert_eq!(
        sb3.read_shell_json()["disabledPlugins"],
        json!(["omarchy.osd"])
    );
}
