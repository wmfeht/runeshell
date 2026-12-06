use std::process::{Command, Stdio};

use crate::error::OmarchyError;
use crate::model::{GuardResults, MenuTree};

const GUARD_GROUPS: usize = 8;

/// Commands whose outputs are captured once per guard batch (mirroring Omarchy's `MenuModel.js`).
const GUARD_READERS: &[&str] = &[
    "omarchy-bar background",
    "omarchy-bar get omarchy.power showPercentage",
    "omarchy-bar get omarchy.clock format",
    "omarchy-bar get omarchy.clock verticalFormat",
    "omarchy-bar position",
    "omarchy-channel-current",
    "omarchy-default-agent",
    "omarchy-default-browser",
    "omarchy-default-editor",
    "omarchy-default-terminal",
    "omarchy-default-dictation",
    "omarchy-dns",
    "omarchy-dock autohide",
    "omarchy-dock position",
    "omarchy-hyprland-corners",
    "omarchy-hyprland-window-transparency",
    "omarchy-hyprland-workspace-layout-default",
    "omarchy-shell notifications isDnd",
    "omarchy-toggle-nightlight --status",
];

fn guard_reader_slot(index: usize) -> String {
    format!("${{__omarchy_read_{index}}}")
}

fn substitute_guard_readers(expression: &str) -> String {
    let mut out = expression.to_owned();
    for (i, reader) in GUARD_READERS.iter().enumerate() {
        let pattern = format!("$({reader})");
        if out.contains(&pattern) {
            out = out.replace(&pattern, &guard_reader_slot(i));
        }
    }
    out
}

fn guard_package_snapshot() -> &'static str {
    concat!(
        "__omarchy_pkg_db=${OMARCHY_PACMAN_DB_PATH:-$(pacman-conf DBPath 2>/dev/null)} || __omarchy_pkg_db=\"\"\n",
        "__omarchy_pkg_db=${__omarchy_pkg_db%/}\n",
        "__omarchy_pkg_cache=${XDG_RUNTIME_DIR:+$XDG_RUNTIME_DIR/omarchy-menu-packages}\n",
        "__omarchy_pkg_stamp=\"\"\n",
        "[[ -z $__omarchy_pkg_db ]] || __omarchy_pkg_stamp=$(stat -c \"%d:%i:%.9Y:%.9Z\" -- \"$__omarchy_pkg_db/local\" 2>/dev/null) || __omarchy_pkg_stamp=\"\"\n",
        "__omarchy_pkg_names=()\n",
        "if [[ -n $__omarchy_pkg_cache && -n $__omarchy_pkg_stamp ]] && { IFS= read -r __omarchy_pkg_line && [[ $__omarchy_pkg_line == \"$__omarchy_pkg_stamp\" ]] && mapfile -t __omarchy_pkg_names; } 2>/dev/null <\"$__omarchy_pkg_cache\"; then :\n",
        "else\n",
        "  __omarchy_pkg_names=()\n",
        "  [[ ! -e $__omarchy_pkg_db/db.lck ]] || __omarchy_pkg_stamp=\"\"\n",
        "  mapfile -t __omarchy_pkg_names < <({ set -o pipefail; pacman -Qq && LC_ALL=C pacman -Qi | awk '/^[A-Za-z]/ { provides = ($0 ~ /^Provides/); sub(/^[^:]*: /, \"\") } provides && $0 != \"None\" { n = split($0, p, \" \"); for (i = 1; i <= n; i++) { sub(/[<>=].*/, \"\", p[i]); print p[i] } }' && echo /; } 2>/dev/null)\n",
        "  if ((${#__omarchy_pkg_names[@]})) && [[ ${__omarchy_pkg_names[-1]} == \"/\" ]]; then unset \"__omarchy_pkg_names[-1]\"; else __omarchy_pkg_stamp=\"\"; fi\n",
        "  if [[ -n $__omarchy_pkg_cache && -n $__omarchy_pkg_stamp && ! -e $__omarchy_pkg_db/db.lck ]] && [[ $(stat -c \"%d:%i:%.9Y:%.9Z\" -- \"$__omarchy_pkg_db/local\" 2>/dev/null) == \"$__omarchy_pkg_stamp\" ]]; then\n",
        "    { printf \"%s\\n\" \"$__omarchy_pkg_stamp\" \"${__omarchy_pkg_names[@]}\" >\"$__omarchy_pkg_cache.$$\" && mv -f -- \"$__omarchy_pkg_cache.$$\" \"$__omarchy_pkg_cache\"; } 2>/dev/null || rm -f -- \"$__omarchy_pkg_cache.$$\" 2>/dev/null || :\n",
        "  fi\n",
        "fi\n",
    )
}

fn guard_helpers() -> String {
    let mut s = String::from("declare -A __omarchy_pkgs=()\n");
    s.push_str(guard_package_snapshot());
    s.push_str(
        concat!(
            "for __omarchy_pkg in \"${__omarchy_pkg_names[@]}\"; do __omarchy_pkgs[$__omarchy_pkg]=1; done\n",
            "__omarchy_pkg_has() { [[ -n ${__omarchy_pkgs[$1]-} ]] && return 0; [[ $1 == *[\\<\\>=]* ]] && { pacman -Q \"$1\" &>/dev/null; return; }; return 1; }\n",
            "omarchy-pkg-present() { local p; for p in \"$@\"; do __omarchy_pkg_has \"$p\" || return 1; done; return 0; }\n",
            "omarchy-pkg-missing() { local p; for p in \"$@\"; do __omarchy_pkg_has \"$p\" || return 0; done; return 1; }\n",
            "omarchy-cmd-present() { local c; for c in \"$@\"; do command -v \"$c\" &>/dev/null || return 1; done; return 0; }\n",
            "omarchy-cmd-missing() { local c; for c in \"$@\"; do command -v \"$c\" &>/dev/null || return 0; done; return 1; }\n",
        ),
    );
    s
}

/// Builds a single batched bash script that evaluates every `when:`, `checked:`, and `disabled:`
/// guard in parallel subshell groups.
#[must_use]
pub fn build_guard_script(tree: &MenuTree) -> String {
    let mut lines = Vec::new();
    for id in &tree.order {
        let Some(entry) = tree.get(id) else {
            continue;
        };
        if !entry.when.is_empty() {
            lines.push(guard_line(&entry.id, 'w', &entry.when));
        }
        if !entry.checked.is_empty() {
            lines.push(guard_line(&entry.id, 'c', &entry.checked));
        }
        if !entry.disabled.is_empty() {
            lines.push(guard_line(&entry.id, 'd', &entry.disabled));
        }
    }
    if lines.is_empty() {
        return String::new();
    }

    let joined = lines.concat();
    let mut start = String::new();
    let mut collect = String::new();
    for (i, reader) in GUARD_READERS.iter().enumerate() {
        let slot = guard_reader_slot(i);
        if !joined.contains(&slot) {
            continue;
        }
        start.push_str(&format!(
            "exec {{__omarchy_read_fd_{i}}}< <({reader} 2>/dev/null)\n"
        ));
        collect.push_str(&format!(
            "IFS= read -r -d '' __omarchy_read_{i} <&${{__omarchy_read_fd_{i}}} || :\n\
             exec {{__omarchy_read_fd_{i}}}<&-\n\
             __omarchy_read_{i}=${{__omarchy_read_{i}%\"${{__omarchy_read_{i}##*[!$'\\n']}}\"}}\n"
        ));
    }

    let mut groups: Vec<String> = vec![String::new(); GUARD_GROUPS.min(lines.len())];
    for (idx, line) in lines.into_iter().enumerate() {
        let bucket = idx % groups.len();
        groups[bucket].push_str(&line);
    }

    let mut script = String::with_capacity(start.len() + collect.len() + joined.len() + 512);
    script.push_str(&start);
    script.push_str(&guard_helpers());
    script.push_str(&collect);
    script.push_str("__omarchy_groups=()\n");
    for group in groups {
        script.push_str("{\n");
        script.push_str(&group);
        script.push_str("} &\n__omarchy_groups+=($!)\n");
    }
    script.push_str(
        "__omarchy_failed=0\n\
         for __omarchy_group in \"${__omarchy_groups[@]}\"; do wait \"$__omarchy_group\" || __omarchy_failed=1; done\n\
         ((__omarchy_failed == 0))\n",
    );
    script
}

fn guard_line(id: &str, tag: char, expression: &str) -> String {
    let substituted = substitute_guard_readers(expression);
    format!(
        "if {{ {substituted}; }} >/dev/null 2>&1; then echo {id}:{tag}:1; else echo {id}:{tag}:0; fi\n"
    )
}

/// Parses stdout lines of `<id>:<w|c|d>:<0|1>` emitted by [`build_guard_script`].
#[must_use]
pub fn parse_guard_output(stdout: &str) -> GuardResults {
    let mut results = GuardResults::default();
    for line in stdout.lines() {
        let mut parts = line.trim().rsplitn(3, ':');
        let (Some(flag), Some(tag), Some(id)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let value = flag == "1";
        match tag {
            "w" => {
                results.when.insert(id.to_owned(), value);
            }
            "c" => {
                results.checked.insert(id.to_owned(), value);
            }
            "d" => {
                results.disabled.insert(id.to_owned(), value);
            }
            _ => {}
        }
    }
    results
}

/// Executes the batched Omarchy guard script and returns the parsed [`GuardResults`].
///
/// # Errors
/// Returns [`OmarchyError::SpawnCommand`] if `bash` cannot be started.
pub fn evaluate_guards(tree: &MenuTree) -> Result<GuardResults, OmarchyError> {
    let script = build_guard_script(tree);
    if script.is_empty() {
        return Ok(GuardResults::default());
    }
    let output = Command::new("bash")
        .args(["-lc", &script])
        .stdin(Stdio::null())
        .output()
        .map_err(|source| OmarchyError::SpawnCommand {
            command: "bash".to_owned(),
            source,
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_guard_output(&stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guard_output_lines() {
        let parsed = parse_guard_output(
            "system.suspend:w:1\nsystem.hibernate:w:0\nappearance.top-bar.background.opaque:c:1\ninstall.editor.vim:d:1\n",
        );
        assert_eq!(parsed.when.get("system.suspend"), Some(&true));
        assert_eq!(parsed.when.get("system.hibernate"), Some(&false));
        assert_eq!(
            parsed.checked.get("appearance.top-bar.background.opaque"),
            Some(&true)
        );
        assert_eq!(parsed.disabled.get("install.editor.vim"), Some(&true));
    }
}
