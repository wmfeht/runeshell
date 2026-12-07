//! Isolated integration tests for `scripts/install-local.sh` and `scripts/uninstall-local.sh`.
//!
//! Every test runs strictly inside a fresh [`tempfile::TempDir`] with overridden `HOME`,
//! `BIN_DIR`, `XDG_*`, `OMARCHY_PATH`, and a completely hermetic `PATH` containing only
//! whitelisted coreutils/`jq` symlinks plus recording stub scripts for `systemctl`, `hyprctl`,
//! `omarchy-restart-shell`, and `omarchy-shell` so the host desktop session and user home
//! directory are never touched.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
    /// `/usr/bin/hyprctl`, `/usr/bin/omarchy-restart-shell`, or `/usr/bin/omarchy-shell`.
    fn install_hermetic_coreutils(&self) {
        const ALLOWED_TOOLS: &[&str] = &[
            "awk", "bash", "cat", "chmod", "cmp", "cp", "dirname", "grep", "install", "jq", "ln",
            "mktemp", "mv", "rm", "touch",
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
            &self.fake_bin.join("omarchy-shell"),
            &format!(
                "#!/usr/bin/env bash\nprintf 'omarchy-shell %s\\n' \"$*\" >> '{log}'\nexit 0\n"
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
        let script = repo_root().join("scripts").join(script_name);
        let isolated_path = self.fake_bin.display().to_string();

        let mut cmd = Command::new("/usr/bin/env");
        cmd.arg("bash")
            .arg(&script)
            .args(args)
            .env_remove("DISPLAY")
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

        cmd.output().expect("execute install/uninstall script")
    }

    fn shell_json_path(&self) -> PathBuf {
        self.config_home.join("omarchy/shell.json")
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
            "bar": { "layout": { "left": [{ "id": "local.omarchy-startmenu" }] } }
        }))
        .expect("serialize shell.json"),
    );
    write_file(
        &sb.bindings_lua_path(),
        "-- user binding\no.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")\n",
    );
    write_file(&sb.bar_off_path(), "");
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
    assert!(install_stdout.contains("local.runeshell-bar"));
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

    // Pre-existing Omarchy shell.json with existing disabledPlugins (including stale `omarchy.bar`
    // from an earlier install) & rich bar.layout
    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "disabledPlugins": ["omarchy.notifications", "omarchy.osd", "omarchy.bar"],
            "bar": {
                "position": "top",
                "layout": {
                    "left": [
                        { "id": "local.omarchy-startmenu" },
                        { "id": "omarchy.workspaces" }
                    ],
                    "center": [
                        { "id": "omarchy.clock", "format": "HH:mm" }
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

    // 2. Bundled extensions synced atomically, stale removed, user override untouched, types installed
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
    // Ensure no leftover staging/backup directories remain under `$XDG_DATA_HOME/runeshell`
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

    // 3. Systemd unit rendered cleanly with quoted paths & 0644 mode
    let unit_path = sb.unit_path("runeshell.service");
    let unit_text = fs::read_to_string(&unit_path).expect("read rendered unit");
    assert_eq!(file_mode(&unit_path), 0o644);
    assert!(!unit_text.contains("@BIN@"));
    assert!(!unit_text.contains("@EXTENSIONS_DIR@"));
    assert!(unit_text.contains(&format!("ExecStart=\"{}\" daemon", installed_bin.display())));
    assert!(unit_text.contains(&format!(
        "Environment=\"RUNESHELL_EXTENSIONS_DIR={}\"",
        ext_dest.display()
    )));
    assert!(
        unit_text
            .lines()
            .filter(|line| *line == "Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config")
            .count()
            == 1,
        "expected exactly one `Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config` in rendered unit:\n{unit_text}"
    );
    assert!(
        unit_text
            .lines()
            .filter(|line| *line == "Environment=MALLOC_ARENA_MAX=2")
            .count()
            == 1,
        "expected exactly one `Environment=MALLOC_ARENA_MAX=2` in rendered unit:\n{unit_text}"
    );
    assert!(
        unit_text
            .lines()
            .filter(|line| *line == "Environment=MALLOC_MMAP_THRESHOLD_=131072")
            .count()
            == 1,
        "expected exactly one `Environment=MALLOC_MMAP_THRESHOLD_=131072` in rendered unit:\n{unit_text}"
    );
    let pos_service = unit_text.find("[Service]").expect("[Service] section");
    let pos_hokum_env = unit_text
        .find("Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config")
        .expect("RUNESHELL_HOKUM_CONFIG_HOME line");
    let pos_malloc_env = unit_text
        .find("Environment=MALLOC_ARENA_MAX=2")
        .expect("MALLOC_ARENA_MAX line");
    let pos_mmap_env = unit_text
        .find("Environment=MALLOC_MMAP_THRESHOLD_=131072")
        .expect("MALLOC_MMAP_THRESHOLD_ line");
    let pos_install = unit_text.find("[Install]").expect("[Install] section");
    assert!(
        pos_service < pos_hokum_env
            && pos_hokum_env < pos_malloc_env
            && pos_malloc_env < pos_mmap_env
            && pos_mmap_env < pos_install,
        "RUNESHELL_HOKUM_CONFIG_HOME, MALLOC_ARENA_MAX, and MALLOC_MMAP_THRESHOLD_ must be inside [Service] section:\n{unit_text}"
    );

    // 4. Quickshell bar placeholder plugin installed & shell.json selects it via `.bar.id`,
    //    stripping stale `omarchy.bar` from `disabledPlugins` while preserving existing entries,
    //    bar.layout, and 0644 mode
    let bar_plugin_dir = sb.config_home.join("omarchy/plugins/local.runeshell-bar");
    assert!(bar_plugin_dir.join("manifest.json").is_file());
    assert!(bar_plugin_dir.join("Bar.qml").is_file());
    assert_eq!(file_mode(&bar_plugin_dir.join("manifest.json")), 0o644);
    assert_eq!(file_mode(&bar_plugin_dir.join("Bar.qml")), 0o644);
    assert_eq!(
        fs::read(bar_plugin_dir.join("manifest.json")).expect("read installed bar manifest"),
        fs::read(repo_root().join("quickshell/local.runeshell-bar/manifest.json"))
            .expect("read repo bar manifest")
    );
    assert_eq!(
        fs::read(bar_plugin_dir.join("Bar.qml")).expect("read installed bar qml"),
        fs::read(repo_root().join("quickshell/local.runeshell-bar/Bar.qml"))
            .expect("read repo bar qml")
    );

    assert_eq!(file_mode(&sb.shell_json_path()), 0o644);
    let shell_val = sb.read_shell_json();
    assert_eq!(shell_val["bar"]["id"], "local.runeshell-bar");
    assert_eq!(
        shell_val["disabledPlugins"],
        json!([
            "omarchy.notifications",
            "omarchy.osd",
            "felixzsh.key-visualizer",
            "io.github.ilkaydnc.omargb",
            "omarchy.image-picker"
        ])
    );
    assert_eq!(
        shell_val["runeshellOwnedPlugins"],
        json!([
            "felixzsh.key-visualizer",
            "io.github.ilkaydnc.omargb",
            "omarchy.image-picker"
        ])
    );
    assert_eq!(shell_val["bar"]["layout"]["center"][0]["format"], "HH:mm");
    assert_eq!(
        shell_val["bar"]["layout"]["left"][0]["id"],
        "local.omarchy-startmenu"
    );

    // 5. Broken bar-off symlink removed
    assert!(fs::symlink_metadata(sb.bar_off_path()).is_err());

    // 6. bindings.lua replaced old startmenu block with runeshell block & preserved 0644 mode
    assert_eq!(file_mode(&sb.bindings_lua_path()), 0o644);
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    assert!(bindings_text.contains("o.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")"));
    assert!(!bindings_text.contains("-- omarchy-startmenu: super-space start"));
    assert!(!bindings_text.contains("/old/bin/omarchy-startmenu toggle"));
    let expected_rebind = format!(
        "o.rebind(\"SUPER + SPACE\", \"Start menu\", \"{} ipc call shell toggle-launcher\")",
        installed_bin.display()
    );
    let expected_theme_t = format!(
        "o.rebind(\"SUPER + CTRL + T\", \"Theme picker\", \"{} picker theme\")",
        installed_bin.display()
    );
    let expected_theme_space = format!(
        "o.rebind(\"SUPER + SHIFT + CTRL + SPACE\", \"Theme picker\", \"{} picker theme\")",
        installed_bin.display()
    );
    let expected_bg_w = format!(
        "o.rebind(\"SUPER + CTRL + W\", \"Background picker\", \"{} picker background\")",
        installed_bin.display()
    );
    let expected_bg_space = format!(
        "o.rebind(\"SUPER + CTRL + SPACE\", \"Background picker\", \"{} picker background\")",
        installed_bin.display()
    );
    assert!(
        bindings_text.contains("-- runeshell: bindings start")
            && bindings_text.contains(&expected_rebind)
            && bindings_text.contains(&expected_theme_t)
            && bindings_text.contains(&expected_theme_space)
            && bindings_text.contains(&expected_bg_w)
            && bindings_text.contains(&expected_bg_space)
            && bindings_text.contains("-- runeshell: bindings end"),
        "unexpected bindings.lua:\n{bindings_text}"
    );

    // 7. External command order: Quickshell bar drops (`omarchy-restart-shell`) BEFORE
    //    `runeshell.service` is started, and `enable` (no `--now`) + `restart` avoids double-start.
    let calls = sb.invocations();
    let pos_disable_old = calls
        .iter()
        .position(|c| c == "systemctl --user disable --now omarchy-startmenu.service")
        .unwrap_or_else(|| panic!("missing disable omarchy-startmenu.service in {calls:?}"));
    let pos_restart_omarchy = calls
        .iter()
        .position(|c| c == "omarchy-restart-shell")
        .unwrap_or_else(|| panic!("missing omarchy-restart-shell in {calls:?}"));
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
        !calls
            .iter()
            .any(|c| c == "systemctl --user enable --now runeshell.service"),
        "must not pass --now to enable before restart (avoids double-starting service): {calls:?}"
    );
    assert!(
        pos_disable_old < pos_restart_omarchy
            && pos_restart_omarchy < pos_daemon_reload
            && pos_daemon_reload < pos_enable
            && pos_enable < pos_restart,
        "cutover order violated; got calls: {calls:?}"
    );
    assert!(calls.iter().any(|c| c == "hyprctl reload"));
    assert!(calls.iter().any(|c| c == "hyprctl configerrors"));

    // 8. Idempotency: running install-local.sh a second time yields identical files
    let first_shell = fs::read_to_string(sb.shell_json_path()).expect("read shell.json 1");
    let first_bindings = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings 1");
    let first_unit = fs::read_to_string(&unit_path).expect("read unit 1");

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
        fs::read_to_string(sb.bindings_lua_path()).expect("read bindings 2"),
        first_bindings
    );
    assert_eq!(
        fs::read_to_string(&unit_path).expect("read unit 2"),
        first_unit
    );
    assert_eq!(
        fs::read_to_string(&hokum_config).expect("read hokum config.kdl 2"),
        hokum_config_initial
    );
}

#[test]
fn install_local_handles_spaces_and_special_chars_in_paths() {
    let sb = TestSandbox::with_dir_names("my o'brien bin 100%", "my share data %dir");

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
    let ext_dest = sb.data_home.join("runeshell/extensions");
    assert!(installed_bin.is_file());
    assert!(ext_dest.join("omarchy.clock/manifest.toml").is_file());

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
        unit_text.contains("Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config"),
        "missing RUNESHELL_HOKUM_CONFIG_HOME in:\n{unit_text}"
    );
    assert!(
        unit_text.contains("Environment=MALLOC_ARENA_MAX=2"),
        "missing MALLOC_ARENA_MAX=2 in:\n{unit_text}"
    );
    assert!(
        !sb.config_home.join("hokum/config.kdl").exists(),
        "install-local.sh must not create hokum/config.kdl when absent"
    );

    // bindings.lua POSIX single-quotes `$bin_path` (`'` -> `'\''`) and Lua-escapes `\` -> `\\`.
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    let expected_lua_bin = installed_bin.display().to_string().replace('\'', "'\\\\''");
    let expected_line = format!(
        "o.rebind(\"SUPER + SPACE\", \"Start menu\", \"'{expected_lua_bin}' ipc call shell toggle-launcher\")",
    );
    let expected_theme_line = format!(
        "o.rebind(\"SUPER + CTRL + T\", \"Theme picker\", \"'{expected_lua_bin}' picker theme\")",
    );
    let expected_bg_line = format!(
        "o.rebind(\"SUPER + CTRL + W\", \"Background picker\", \"'{expected_lua_bin}' picker background\")",
    );
    assert!(
        bindings_text.contains(&expected_line)
            && bindings_text.contains(&expected_theme_line)
            && bindings_text.contains(&expected_bg_line),
        "expected POSIX+Lua-escaped path in bindings.lua:\nexpected: {expected_line}\nactual:\n{bindings_text}"
    );
    // Newly created shell.json & bindings.lua get mode 0644 (not mktemp's 0600).
    assert_eq!(file_mode(&sb.shell_json_path()), 0o644);
    assert_eq!(file_mode(&sb.bindings_lua_path()), 0o644);
}

#[test]
fn install_local_initializes_shell_json_from_omarchy_default_when_absent_and_falls_back_to_omarchy_shell()
 {
    let sb = TestSandbox::new();
    // Remove omarchy-restart-shell stub to exercise fallback to `omarchy-shell shell rescanPlugins`.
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
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
        None,
    );
    assert!(
        out.status.success(),
        "install-local.sh failed: {}",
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

    let calls = sb.invocations();
    assert!(
        calls
            .iter()
            .any(|c| c == "omarchy-shell shell rescanPlugins"),
        "expected fallback to omarchy-shell shell rescanPlugins during install, got {calls:?}"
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

    // Seed an installed runeshell + legacy omarchy-startmenu state.
    write_executable(&sb.bin_dir.join("runeshell"), "#!/usr/bin/env bash\n");
    std::os::unix::fs::symlink(
        sb.bin_dir.join("runeshell"),
        sb.bin_dir.join("omarchy-startmenu"),
    )
    .expect("create startmenu symlink");
    write_file(&sb.unit_path("runeshell.service"), "[Unit]\n");
    write_file(&sb.unit_path("omarchy-startmenu.service"), "[Unit]\n");
    write_file(
        &sb.data_home
            .join("runeshell/extensions/omarchy.clock/init.luau"),
        "return {}\n",
    );
    write_file(&sb.state_home.join("runeshell/runtime.json"), "{}\n");
    let user_cfg_file = sb
        .config_home
        .join("runeshell/extensions/user.custom/init.luau");
    write_file(&user_cfg_file, "-- keep unless --purge-config\n");

    // Broken symlinks for legacy plugin & bar-off toggle should also be removed cleanly,
    // along with the installed Quickshell bar placeholder plugin.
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

    // Mix of object-form AND string-form `"local.omarchy-startmenu"` entries across layout zones.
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
                        "omarchy.power"
                    ]
                }
            }
        }))
        .expect("serialize installed shell.json"),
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
o.rebind(\"SUPER + CTRL + T\", \"Theme picker\", \"/local/runeshell picker theme\")
o.rebind(\"SUPER + SHIFT + CTRL + SPACE\", \"Theme picker\", \"/local/runeshell picker theme\")
o.rebind(\"SUPER + CTRL + W\", \"Background picker\", \"/local/runeshell picker background\")
o.rebind(\"SUPER + CTRL + SPACE\", \"Background picker\", \"/local/runeshell picker background\")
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

    // Binaries, units, data, state, Quickshell bar placeholder, legacy plugin symlink, and bar-off symlink removed
    assert!(!sb.bin_dir.join("runeshell").exists());
    assert!(fs::symlink_metadata(sb.bin_dir.join("omarchy-startmenu")).is_err());
    assert!(!sb.unit_path("runeshell.service").exists());
    assert!(!sb.unit_path("omarchy-startmenu.service").exists());
    assert!(!sb.data_home.join("runeshell").exists());
    assert!(!sb.state_home.join("runeshell").exists());
    assert!(fs::symlink_metadata(&bar_placeholder_dir).is_err());
    assert!(fs::symlink_metadata(&legacy_plugin_dir).is_err());
    assert!(fs::symlink_metadata(sb.bar_off_path()).is_err());

    // User config preserved without --purge-config
    assert!(user_cfg_file.is_file());

    // bindings.lua stripped BOTH blocks, kept user binding cleanly, and preserved 0644 mode
    assert_eq!(file_mode(&sb.bindings_lua_path()), 0o644);
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    assert_eq!(
        bindings_text,
        "-- User binding before\no.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")\n"
    );

    // shell.json cleared `.bar.id`, removed legacy `omarchy.bar`, restored BOTH object-form and
    // string-form entries, and preserved 0644 mode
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
        json!(["omarchy.menu", "omarchy.power"])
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
o.rebind(\"SUPER + CTRL + T\", \"Theme picker\", \"/local/runeshell picker theme\")
o.rebind(\"SUPER + SHIFT + CTRL + SPACE\", \"Theme picker\", \"/local/runeshell picker theme\")
o.rebind(\"SUPER + CTRL + W\", \"Background picker\", \"/local/runeshell picker background\")
o.rebind(\"SUPER + CTRL + SPACE\", \"Background picker\", \"/local/runeshell picker background\")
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
    // 1. Pre-existing user-disabled `felixzsh.key-visualizer` must NOT be re-enabled in
    //    `runeshellOwnedPlugins`, while `io.github.ilkaydnc.omargb` is owned by RuneShell.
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
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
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
        &["--binary", sb.dummy_binary.to_str().expect("utf8 path")],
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
        &["--binary", sb2.dummy_binary.to_str().expect("utf8 path")],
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

    // 1. Commented RUNESHELL_HOKUM_CONFIG_HOME / MALLOC_ARENA_MAX / MALLOC_MMAP_THRESHOLD_ in
    //    [Service] without RUNESHELL_EXTENSIONS_DIR must still inject all active directives inside
    //    [Service] (before [Install]).
    let out1 = run_render(
        "commented.service",
        "\
[Unit]
Description=Test

[Service]
ExecStart=\"@BIN@\" daemon
# Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config
; Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config
# Environment=MALLOC_ARENA_MAX=2
# Environment=MALLOC_MMAP_THRESHOLD_=131072

[Install]
WantedBy=graphical-session.target
",
    );
    let pos_service = out1.find("[Service]").expect("[Service]");
    let pos_env = out1
        .find("\nEnvironment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config\n")
        .expect("active env inserted");
    let pos_malloc = out1
        .find("\nEnvironment=MALLOC_ARENA_MAX=2\n")
        .expect("active MALLOC_ARENA_MAX inserted");
    let pos_mmap = out1
        .find("\nEnvironment=MALLOC_MMAP_THRESHOLD_=131072\n")
        .expect("active MALLOC_MMAP_THRESHOLD_ inserted");
    let pos_install = out1.find("[Install]").expect("[Install]");
    assert!(
        pos_service < pos_env
            && pos_env < pos_malloc
            && pos_malloc < pos_mmap
            && pos_mmap < pos_install,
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
            "Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config\nEnvironment=MALLOC_ARENA_MAX=2\nEnvironment=MALLOC_MMAP_THRESHOLD_=131072\n"
        ),
        "expected directives appended at EOF inside [Service]:\n{out2}"
    );

    // 3. Existing active directives inside [Service] are never duplicated.
    let out3 = run_render(
        "already_present.service",
        "\
[Service]
Environment=\"RUNESHELL_EXTENSIONS_DIR=@EXTENSIONS_DIR@\"
Environment=\"RUNESHELL_HOKUM_CONFIG_HOME=%h/.config\"
Environment=MALLOC_ARENA_MAX=2
Environment=MALLOC_MMAP_THRESHOLD_=131072

[Install]
WantedBy=graphical-session.target
",
    );
    assert_eq!(
        out3.matches("RUNESHELL_HOKUM_CONFIG_HOME=").count(),
        1,
        "must not duplicate active RUNESHELL_HOKUM_CONFIG_HOME:\n{out3}"
    );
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
