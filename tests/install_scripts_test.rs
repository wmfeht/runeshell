//! Isolated integration tests for `scripts/install-local.sh` and `scripts/uninstall-local.sh`.
//!
//! Every test runs strictly inside a fresh [`tempfile::TempDir`] with overridden `HOME`,
//! `BIN_DIR`, `XDG_*`, `OMARCHY_PATH`, and a controlled `PATH` containing recording stub scripts
//! for `systemctl`, `hyprctl`, `omarchy-restart-shell`, and `omarchy-shell` so the host desktop
//! session and user home directory are never touched.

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

/// Captures a deterministic snapshot of every path under `root` (relative path -> kind/content)
/// so `--dry-run` tests can prove zero filesystem mutations occurred.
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
        let temp = tempfile::tempdir().expect("create isolated tempdir");
        let root = temp.path();

        let home = root.join("home");
        let bin_dir = root.join("local-bin");
        let config_home = root.join("config");
        let data_home = root.join("data");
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
    assert!(install_stdout.contains("omarchy.bar"));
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
fn install_local_full_flow_and_idempotency() {
    let sb = TestSandbox::new();

    // Pre-existing stale bundled extension (must be cleaned up on sync)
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

    // Pre-existing Omarchy shell.json with existing disabledPlugins & rich bar.layout
    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "disabledPlugins": ["omarchy.notifications", "omarchy.osd"],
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

    // Pre-existing bar-off toggle
    write_file(&sb.bar_off_path(), "1\n");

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

    // 1. Binary installed with executable bit & symlink omarchy-startmenu -> runeshell
    let installed_bin = sb.bin_dir.join("runeshell");
    let startmenu_link = sb.bin_dir.join("omarchy-startmenu");
    assert!(installed_bin.is_file());
    let mode = fs::metadata(&installed_bin)
        .expect("bin metadata")
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "installed binary must be executable");
    assert_eq!(
        fs::read(&installed_bin).expect("read installed bin"),
        fs::read(&sb.dummy_binary).expect("read dummy bin")
    );
    assert!(
        fs::symlink_metadata(&startmenu_link)
            .expect("symlink metadata")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(&startmenu_link).expect("read_link"),
        installed_bin
    );

    // 2. Bundled extensions synced, stale removed, user override untouched, types installed
    let ext_dest = sb.data_home.join("runeshell/extensions");
    assert!(ext_dest.join("omarchy.clock/manifest.toml").is_file());
    assert!(
        ext_dest
            .join("local.omarchy-startmenu/manifest.toml")
            .is_file()
    );
    assert!(
        !ext_dest.join("stale.removed").exists(),
        "stale bundled extension should have been removed"
    );
    assert_eq!(
        fs::read_to_string(&user_override).expect("read user override"),
        "-- user override\nreturn {}\n"
    );
    let types_dest = sb.data_home.join("runeshell/types/runeshell.d.luau");
    assert_eq!(
        fs::read(&types_dest).expect("read installed types"),
        fs::read(repo_root().join("types/runeshell.d.luau")).expect("read repo types")
    );

    // 3. Systemd unit rendered cleanly without leftover placeholders
    let unit_text =
        fs::read_to_string(sb.unit_path("runeshell.service")).expect("read rendered unit");
    assert!(!unit_text.contains("@BIN@"));
    assert!(!unit_text.contains("@EXTENSIONS_DIR@"));
    assert!(unit_text.contains(&format!("ExecStart={} daemon", installed_bin.display())));
    assert!(unit_text.contains(&format!(
        "Environment=RUNESHELL_EXTENSIONS_DIR={}",
        ext_dest.display()
    )));

    // 4. shell.json updated preserving existing disabledPlugins & bar.layout
    let shell_val = sb.read_shell_json();
    assert_eq!(
        shell_val["disabledPlugins"],
        json!(["omarchy.notifications", "omarchy.osd", "omarchy.bar"])
    );
    assert_eq!(shell_val["bar"]["layout"]["center"][0]["format"], "HH:mm");
    assert_eq!(
        shell_val["bar"]["layout"]["left"][0]["id"],
        "local.omarchy-startmenu"
    );

    // 5. bar-off toggle removed
    assert!(!sb.bar_off_path().exists());

    // 6. bindings.lua replaced old startmenu block with runeshell block, preserving user binding
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    assert!(bindings_text.contains("o.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")"));
    assert!(!bindings_text.contains("-- omarchy-startmenu: super-space start"));
    assert!(!bindings_text.contains("/old/bin/omarchy-startmenu toggle"));
    let expected_rebind = format!(
        "o.rebind(\"SUPER + SPACE\", \"Start menu\", \"{} ipc call shell toggle-launcher\")",
        installed_bin.display()
    );
    assert!(
        bindings_text.contains("-- runeshell: bindings start")
            && bindings_text.contains(&expected_rebind)
            && bindings_text.contains("-- runeshell: bindings end"),
        "unexpected bindings.lua:\n{bindings_text}"
    );

    // 7. External command invocations verified
    let calls = sb.invocations();
    assert!(
        calls
            .iter()
            .any(|c| c == "systemctl --user disable --now omarchy-startmenu.service"),
        "missing disable omarchy-startmenu.service in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "systemctl --user daemon-reload"),
        "missing daemon-reload in {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c == "systemctl --user enable --now runeshell.service"),
        "missing enable runeshell.service in {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c == "systemctl --user restart runeshell.service"),
        "missing restart runeshell.service in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "omarchy-restart-shell"),
        "missing omarchy-restart-shell in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "hyprctl reload"),
        "missing hyprctl reload in {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "hyprctl configerrors"),
        "missing hyprctl configerrors in {calls:?}"
    );

    // 8. Idempotency: running install-local.sh a second time yields identical files
    let first_shell = fs::read_to_string(sb.shell_json_path()).expect("read shell.json 1");
    let first_bindings = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings 1");
    let first_unit = fs::read_to_string(sb.unit_path("runeshell.service")).expect("read unit 1");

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
        fs::read_to_string(sb.unit_path("runeshell.service")).expect("read unit 2"),
        first_unit
    );
}

#[test]
fn install_local_initializes_shell_json_from_omarchy_default_when_absent() {
    let sb = TestSandbox::new();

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

    let shell_val = sb.read_shell_json();
    assert_eq!(shell_val["disabledPlugins"], json!(["omarchy.bar"]));
    assert_eq!(shell_val["bar"]["layout"]["left"][0]["id"], "omarchy.menu");
    assert_eq!(
        shell_val["bar"]["layout"]["left"][1]["id"],
        "omarchy.workspaces"
    );
}

#[test]
fn uninstall_local_restores_full_default_omarchy_stack_and_respects_purge_config() {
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

    let legacy_plugin_dir = sb
        .config_home
        .join("omarchy/plugins/local.omarchy-startmenu");
    write_file(&legacy_plugin_dir.join("manifest.json"), "{}\n");
    write_file(&sb.bar_off_path(), "1\n");

    write_file(
        &sb.shell_json_path(),
        &serde_json::to_string_pretty(&json!({
            "version": 1,
            "disabledPlugins": ["omarchy.notifications", "omarchy.bar", "omarchy.osd"],
            "bar": {
                "position": "top",
                "layout": {
                    "left": [
                        { "id": "local.omarchy-startmenu", "custom": true },
                        { "id": "omarchy.workspaces" }
                    ],
                    "center": [
                        { "id": "omarchy.clock", "format": "HH:mm" }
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

    // Binaries, units, data, state, legacy plugin, and bar-off removed
    assert!(!sb.bin_dir.join("runeshell").exists());
    assert!(fs::symlink_metadata(sb.bin_dir.join("omarchy-startmenu")).is_err());
    assert!(!sb.unit_path("runeshell.service").exists());
    assert!(!sb.unit_path("omarchy-startmenu.service").exists());
    assert!(!sb.data_home.join("runeshell").exists());
    assert!(!sb.state_home.join("runeshell").exists());
    assert!(!legacy_plugin_dir.exists());
    assert!(!sb.bar_off_path().exists());

    // User config preserved without --purge-config
    assert!(user_cfg_file.is_file());

    // bindings.lua stripped BOTH blocks and kept user binding cleanly
    let bindings_text = fs::read_to_string(sb.bindings_lua_path()).expect("read bindings.lua");
    assert_eq!(
        bindings_text,
        "-- User binding before\no.bind(\"SUPER + RETURN\", \"Terminal\", \"ghostty\")\n"
    );

    // shell.json restored default Omarchy bar & menu while preserving other disabledPlugins
    let shell_val = sb.read_shell_json();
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

    // 2. Fallback to `omarchy-shell shell rescanPlugins` when `omarchy-restart-shell` is absent
    //    AND `--purge-config` removes `$XDG_CONFIG_HOME/runeshell`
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
    let fallback_calls = sb.invocations();
    assert!(
        fallback_calls
            .iter()
            .any(|c| c == "omarchy-shell shell rescanPlugins"),
        "expected fallback to omarchy-shell shell rescanPlugins, got {fallback_calls:?}"
    );
}

#[test]
fn hyprctl_configerrors_causes_nonzero_exit_for_install_and_uninstall() {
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

    let uninstall_out = sb.run_script("uninstall-local.sh", &[], Some("test-hypr-sig"));
    assert!(
        !uninstall_out.status.success(),
        "uninstall-local.sh must fail when hyprctl configerrors is non-empty"
    );
    let uninstall_stderr = String::from_utf8_lossy(&uninstall_out.stderr);
    assert!(
        uninstall_stderr.contains("Hyprland config errors")
            && uninstall_stderr.contains("invalid dispatcher on line 42"),
        "unexpected uninstall stderr: {uninstall_stderr}"
    );
}
