//! Dynamic system Nerd Font discovery, process-wide Rune registration, and fallback family stacks.
//!
//! Why this exists:
//! 1. Rune intentionally skips Private Use Area (`U+E000..=U+F8FF`, `U+F0000..=U+10FFFF`) codepoints
//!    during automatic system fallback lookup, so PUA Nerd Font icons inside `Family::Sans` /
//!    `Family::Mono` text (e.g. workspace layout glyphs `󱓻`, location pins `\u{f041} PILOT POINT`,
//!    lock badges `󰌾`) only render when a Nerd Font is explicitly present in the active family stack.
//! 2. On Linux/Omarchy, `fontique`'s `SystemFonts::family_uncached` aborts with `None` whenever a
//!    user's `~/.config/fontconfig/fonts.conf` has a strong `prepend_first` rule on `monospace`
//!    (e.g. `FiraCode Nerd Font`) and an app requests a different monospace family by name (e.g.
//!    `JetBrainsMono Nerd Font`), because fontconfig prepends the user's `monospace` font ahead of
//!    the requested family in `FcFontSort`.
//!
//! By discovering the user's preferred Nerd Font (starting with fontconfig's active `monospace`
//! Nerd Font, then installed system Nerd Fonts), registering its raw font bytes directly into Rune's
//! process-wide face registry via [`rune::text::add_font`], and appending its canonical family name
//! to RuneShell's `(sans, mono)` stacks, every Nerd Font glyph renders crisply from frame 0 in both
//! dedicated icon elements and mixed UI text — without hardcoding a single Nerd Font family name.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Default fallback Nerd Font family name used when no system Nerd Font can be discovered.
pub const DEFAULT_NERD_FONT_FAMILY: &str = "JetBrainsMono Nerd Font";

/// Omarchy custom icon font family name (e.g. `\u{e900}` start menu logo glyph).
pub const OMARCHY_ICON_FONT_FAMILY: &str = "omarchy";

/// Maximum directories visited during fallback filesystem font directory scans.
const MAX_FONT_SCAN_DIRS: usize = 512;

/// Upper bound for waiting on `fc-match` / `fc-list` subprocesses before falling back.
const FC_COMMAND_TIMEOUT: Duration = Duration::from_millis(1800);

/// Maximum stdout bytes accepted from a single fontconfig query subprocess (4 MiB).
const MAX_FC_STDOUT_BYTES: u64 = 4 * 1024 * 1024;

/// A candidate font face discovered via fontconfig or filesystem font directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontCandidate {
    /// Family name(s) reported by fontconfig (possibly comma-separated) or inferred from filename.
    pub family: String,
    /// Style name(s) reported by fontconfig (e.g. `"Regular"`, `"Retina,Regular"`, `"Bold"`).
    pub style: String,
    /// Path to the font file on disk.
    pub path: PathBuf,
}

/// Process-wide resolved shell font configuration registered into Rune.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellFonts {
    /// Canonical family name registered for Nerd Font glyphs (e.g. `"FiraCode Nerd Font"` or
    /// `"JetBrainsMono Nerd Font"`).
    pub nerd_family: &'static str,
    /// Path on disk loaded for [`Self::nerd_family`], when a system Nerd Font was discovered.
    pub nerd_font_path: Option<PathBuf>,
    /// CSS font family list for Rune's `Family::Sans` slot (primary UI font + Nerd Font fallback).
    pub sans: &'static str,
    /// CSS font family list for Rune's `Family::Mono` slot (primary mono font + Nerd Font fallback).
    pub mono: &'static str,
}

impl ShellFonts {
    /// Returns the `(sans, mono)` CSS family lists suitable for `rune::AppSpec::families`.
    #[must_use]
    pub const fn app_families(&self) -> (&'static str, &'static str) {
        (self.sans, self.mono)
    }

    /// Builds `(sans, mono)` CSS family lists when an optional custom interface font is configured
    /// in Unified Settings, always preserving RuneShell's primary fallback and discovered Nerd Font.
    #[must_use]
    pub fn families_with_custom_ui(&self, custom_ui: Option<&str>) -> (String, String) {
        let nerd = self.nerd_font_path.as_ref().map(|_| self.nerd_family);
        build_shell_family_lists(custom_ui, strata_kit::fonts::FAMILY, nerd)
    }
}

/// Returns the process-wide [`ShellFonts`] configuration, discovering and registering the best
/// installed Nerd Font (and optional `omarchy` icon font) into Rune on first call.
#[must_use]
pub fn shell_fonts() -> &'static ShellFonts {
    static SHELL_FONTS: OnceLock<ShellFonts> = OnceLock::new();
    SHELL_FONTS.get_or_init(discover_and_register_shell_fonts)
}

/// Returns the active registered Nerd Font family name for explicit icon/glyph elements
/// (`BarGlyph::NerdFont`, `ViewNode::Icon`, `ViewNode::BarIconButton`, `ViewNode::PanelHero`).
#[must_use]
pub fn active_nerd_font_family() -> &'static str {
    shell_fonts().nerd_family
}

/// Returns `true` if `path` has a font file extension Rune's text engine can register.
#[must_use]
pub fn is_supported_font_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "ttf" | "otf" | "ttc" | "otc"
            )
        })
}

/// Returns `true` when `family` names a Nerd Font patched family or Symbols Nerd Font.
#[must_use]
pub fn is_nerd_family_name(family: &str) -> bool {
    family.split(',').any(|part| {
        let lower = part.trim().to_ascii_lowercase();
        lower.contains("nerd")
            || lower.ends_with(" nf")
            || lower.ends_with(" nfm")
            || lower.ends_with(" nfp")
    })
}

/// Returns `true` when `family` or `path` identifies a Nerd Font patched face or Symbols Nerd Font.
#[must_use]
pub fn is_nerd_font_candidate(family: &str, path: &Path) -> bool {
    if !is_supported_font_path(path) {
        return false;
    }

    if is_nerd_family_name(family) {
        return true;
    }

    let stem_lower = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    stem_lower.contains("nerd")
        || stem_lower.contains("nerdfont")
        || stem_lower.contains("nerd-font")
        || stem_lower.contains("nerd_font")
}

/// Parses tab-separated `%{family}\t%{style}\t%{file}` lines emitted by `fc-match` or `fc-list`.
#[must_use]
pub fn parse_fc_output(output: &str) -> Vec<FontCandidate> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, '\t');
        let Some(family) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(style) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(file) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        out.push(FontCandidate {
            family: family.to_owned(),
            style: style.to_owned(),
            path: PathBuf::from(file),
        });
    }
    out
}

/// Selects the best Nerd Font candidate, preferring `preferred_mono` (the user's active fontconfig
/// `monospace` font) whenever it is a Nerd Font, and otherwise picking the highest-ranked installed
/// Regular Nerd Font from `candidates`.
#[must_use]
pub fn select_best_nerd_font(
    preferred_mono: Option<&FontCandidate>,
    candidates: &[FontCandidate],
) -> Option<FontCandidate> {
    rank_nerd_font_candidates(preferred_mono, candidates)
        .into_iter()
        .next()
}

/// Orders all eligible Nerd Font candidates from most preferred to least preferred (deduplicated by
/// file path).
#[must_use]
pub fn rank_nerd_font_candidates(
    preferred_mono: Option<&FontCandidate>,
    candidates: &[FontCandidate],
) -> Vec<FontCandidate> {
    let mut ordered: Vec<FontCandidate> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    if let Some(mono) = preferred_mono
        && is_nerd_font_candidate(&mono.family, &mono.path)
    {
        seen_paths.insert(mono.path.clone());
        ordered.push(mono.clone());
    }

    let mut ranked: Vec<(NerdRankKey, &FontCandidate)> = candidates
        .iter()
        .filter(|c| is_nerd_font_candidate(&c.family, &c.path))
        .map(|c| (nerd_rank_key(c), c))
        .collect();
    ranked.sort_by(|(a, _), (b, _)| a.cmp(b));

    for (_, candidate) in ranked {
        if seen_paths.insert(candidate.path.clone()) {
            ordered.push(candidate.clone());
        }
    }

    ordered
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct NerdRankKey {
    family_tier: u8,
    variant_penalty: u8,
    style_penalty: u8,
    family_lower: String,
    path: PathBuf,
}

fn primary_family_lower(family: &str) -> String {
    family
        .split(',')
        .next()
        .unwrap_or(family)
        .trim()
        .to_ascii_lowercase()
}

fn nerd_rank_key(candidate: &FontCandidate) -> NerdRankKey {
    let family_lower = primary_family_lower(&candidate.family);
    let stem_lower = candidate
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let family_tier = if family_lower.starts_with("jetbrainsmono nerd")
        || family_lower.starts_with("jetbrainsmono nf")
        || stem_lower.starts_with("jetbrainsmononerd")
    {
        0
    } else if family_lower.starts_with("firacode nerd")
        || family_lower.starts_with("firacode nf")
        || family_lower.starts_with("caskaydiamono nerd")
        || family_lower.starts_with("caskaydiacove nerd")
        || stem_lower.starts_with("firacodenerd")
        || stem_lower.starts_with("caskaydiamononerd")
        || stem_lower.starts_with("caskaydiacovenerd")
    {
        1
    } else if family_lower.starts_with("symbols nerd") || stem_lower.starts_with("symbolsnerd") {
        2
    } else {
        3
    };

    // Standard Nerd Font icons (neither `Propo` nor `Mono` suffix) match Omarchy bar/panel metrics.
    let variant_penalty = if family_lower.contains("propo") || stem_lower.contains("propo") {
        1
    } else if family_lower.ends_with(" mono")
        || family_lower.contains("nerd font mono")
        || family_lower.ends_with(" nfm")
        || stem_lower.contains("nerdfontmono")
    {
        2
    } else {
        0
    };

    let style_penalty = style_rank_penalty(&candidate.style, &stem_lower);

    NerdRankKey {
        family_tier,
        variant_penalty,
        style_penalty,
        family_lower,
        path: candidate.path.clone(),
    }
}

fn style_rank_penalty(style: &str, stem_lower: &str) -> u8 {
    let primary_style = style
        .split(',')
        .next()
        .unwrap_or(style)
        .trim()
        .to_ascii_lowercase();

    if primary_style.contains("italic")
        || primary_style.contains("oblique")
        || stem_lower.contains("italic")
        || stem_lower.contains("oblique")
    {
        return 4;
    }

    if primary_style == "regular"
        || (primary_style.is_empty() && stem_lower.contains("regular"))
        || (primary_style.is_empty()
            && !stem_lower.contains("bold")
            && !stem_lower.contains("light")
            && !stem_lower.contains("medium")
            && !stem_lower.contains("thin")
            && !stem_lower.contains("black")
            && !stem_lower.contains("retina")
            && !stem_lower.contains("semibold")
            && !stem_lower.contains("extrabold"))
    {
        return 0;
    }

    if matches!(primary_style.as_str(), "retina" | "book" | "medium")
        || stem_lower.contains("retina")
        || stem_lower.contains("medium")
    {
        return 1;
    }

    if primary_style.contains("semibold")
        || primary_style.contains("bold")
        || primary_style.contains("light")
        || stem_lower.contains("semibold")
        || stem_lower.contains("bold")
        || stem_lower.contains("light")
    {
        return 2;
    }

    3
}

/// Scans `dirs` recursively (bounded) for supported Nerd Font files without invoking external tools.
#[must_use]
pub fn scan_nerd_font_dirs(dirs: &[PathBuf]) -> Vec<FontCandidate> {
    let mut found = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();

    while let Some(dir) = stack.pop() {
        let canonical = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if visited_dirs.len() >= MAX_FONT_SCAN_DIRS || !visited_dirs.insert(canonical) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if !is_nerd_font_candidate("", &path) || !seen_files.insert(path.clone()) {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_owned();
            found.push(FontCandidate {
                family: stem,
                style: String::new(),
                path,
            });
        }
    }

    found
}

/// Builds deduplicated, CSS-quoted `(sans, mono)` font family lists from an optional custom UI
/// family, the primary bundled family (`base_family`), and an optional discovered Nerd Font family.
#[must_use]
pub fn build_shell_family_lists(
    custom_ui: Option<&str>,
    base_family: &str,
    nerd_family: Option<&str>,
) -> (String, String) {
    let sans = join_css_families([custom_ui, Some(base_family), nerd_family]);
    let mono = join_css_families([Some(base_family), nerd_family]);
    (sans, mono)
}

fn join_css_families<'a>(families: impl IntoIterator<Item = Option<&'a str>>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut seen_lower: HashSet<String> = HashSet::new();

    for raw in families.into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(quoted) = strata_kit::typography::quote_family(trimmed) else {
            continue;
        };
        if seen_lower.insert(trimmed.to_ascii_lowercase()) {
            out.push(quoted);
        }
    }

    out.join(", ")
}

fn default_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = env::var_os("HOME").map(PathBuf::from);
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    if let Some(d) = data_home {
        dirs.push(d.join("fonts"));
    }
    if let Some(h) = home {
        dirs.push(h.join(".fonts"));
    }
    let data_dirs =
        env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    for dir in data_dirs.split(':').filter(|d| !d.is_empty()) {
        dirs.push(Path::new(dir).join("fonts"));
    }
    dirs
}

/// Selects the first CSS-quotable family name from `families` satisfying `predicate`.
///
/// Prevents multi-family `.ttc`/`.otc` collections or unquotable family names from returning a
/// mismatched canonical family name.
#[must_use]
pub fn select_registered_family(
    families: &[String],
    mut predicate: impl FnMut(&str) -> bool,
) -> Option<String> {
    families
        .iter()
        .find(|name| strata_kit::typography::quote_family(name).is_some() && predicate(name))
        .cloned()
}

fn run_command_stdout_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;

    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut limited = stdout.take(MAX_FC_STDOUT_BYTES);
        let _ = limited.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    tracing::warn!(
                        program,
                        timeout_ms = timeout.as_millis(),
                        "font discovery subprocess timed out; killing and falling back"
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(
                    Duration::from_millis(10).min(deadline.saturating_duration_since(now)),
                );
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let status = status?;
    let bytes = rx.recv_timeout(Duration::from_millis(200)).ok()?;
    let _ = reader.join();
    if !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn query_fc_match(pattern: &str) -> Option<FontCandidate> {
    let stdout = run_command_stdout_with_timeout(
        "fc-match",
        &["--format=%{family}\t%{style}\t%{file}\n", pattern],
        FC_COMMAND_TIMEOUT,
    )?;
    parse_fc_output(&stdout).into_iter().next()
}

fn query_fc_list() -> Vec<FontCandidate> {
    let Some(stdout) = run_command_stdout_with_timeout(
        "fc-list",
        &["--format=%{family}\t%{style}\t%{file}\n"],
        FC_COMMAND_TIMEOUT,
    ) else {
        return Vec::new();
    };
    parse_fc_output(&stdout)
}

fn register_font_file_matching(path: &Path, predicate: impl FnMut(&str) -> bool) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let families = rune::text::add_font(bytes);
    select_registered_family(&families, predicate)
}

fn register_nerd_font_file(path: &Path) -> Option<String> {
    register_font_file_matching(path, is_nerd_family_name)
}

fn preload_omarchy_icon_font() {
    let candidate = query_fc_match(OMARCHY_ICON_FONT_FAMILY).filter(|c| {
        primary_family_lower(&c.family) == OMARCHY_ICON_FONT_FAMILY
            && is_supported_font_path(&c.path)
    });
    let fallback_path = Path::new("/usr/share/fonts/omarchy/omarchy.ttf");
    let path = candidate
        .map(|c| c.path)
        .or_else(|| fallback_path.is_file().then(|| fallback_path.to_path_buf()));

    if let Some(path) = path
        && let Some(family) = register_font_file_matching(&path, |f| {
            f.trim().eq_ignore_ascii_case(OMARCHY_ICON_FONT_FAMILY)
        })
    {
        tracing::debug!(
            family = %family,
            path = %path.display(),
            "preloaded omarchy icon font into Rune"
        );
    }
}

fn discover_and_register_shell_fonts() -> ShellFonts {
    if !rune::text::system_fonts_enabled() {
        return fallback_shell_fonts();
    }

    preload_omarchy_icon_font();

    // Fast path: check fontconfig's active monospace Regular Roman face first.
    let preferred_mono = query_fc_match("monospace:weight=regular:slant=roman");
    if let Some(mono) = preferred_mono.as_ref()
        && is_nerd_font_candidate(&mono.family, &mono.path)
        && let Some(canonical_family) = register_nerd_font_file(&mono.path)
    {
        tracing::info!(
            family = %canonical_family,
            path = %mono.path.display(),
            source = "fontconfig-monospace",
            "registered system Nerd Font into Rune"
        );
        return build_registered_shell_fonts(canonical_family, mono.path.clone());
    }

    // Fallback: enumerate installed fonts via fc-list, or walk standard font directories.
    let mut candidates = query_fc_list();
    if candidates.is_empty() {
        candidates = scan_nerd_font_dirs(&default_font_dirs());
    }

    for candidate in rank_nerd_font_candidates(preferred_mono.as_ref(), &candidates) {
        if let Some(canonical_family) = register_nerd_font_file(&candidate.path) {
            tracing::info!(
                family = %canonical_family,
                path = %candidate.path.display(),
                source = "system-fallback",
                "registered system Nerd Font into Rune"
            );
            return build_registered_shell_fonts(canonical_family, candidate.path);
        }
    }

    tracing::warn!(
        "no system Nerd Font discovered; Private Use Area glyphs may render as fallback boxes"
    );
    fallback_shell_fonts()
}

fn build_registered_shell_fonts(canonical_family: String, path: PathBuf) -> ShellFonts {
    let (sans, mono) =
        build_shell_family_lists(None, strata_kit::fonts::FAMILY, Some(&canonical_family));
    let nerd_family: &'static str = Box::leak(canonical_family.into_boxed_str());
    let sans_static: &'static str = Box::leak(sans.into_boxed_str());
    let mono_static: &'static str = Box::leak(mono.into_boxed_str());
    ShellFonts {
        nerd_family,
        nerd_font_path: Some(path),
        sans: sans_static,
        mono: mono_static,
    }
}

fn fallback_shell_fonts() -> ShellFonts {
    ShellFonts {
        nerd_family: DEFAULT_NERD_FONT_FAMILY,
        nerd_font_path: None,
        sans: strata_kit::fonts::FAMILIES.0,
        mono: strata_kit::fonts::FAMILIES.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(family: &str, style: &str, path: &str) -> FontCandidate {
        FontCandidate {
            family: family.to_owned(),
            style: style.to_owned(),
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn nerd_font_candidate_detection_matches_known_families_and_rejects_non_nerd() {
        assert!(is_nerd_font_candidate(
            "FiraCode Nerd Font",
            Path::new("/usr/share/fonts/TTF/FiraCodeNerdFont-Regular.ttf")
        ));
        assert!(is_nerd_font_candidate(
            "JetBrainsMono Nerd Font,JetBrainsMono NF",
            Path::new("/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf")
        ));
        assert!(is_nerd_font_candidate(
            "JetBrainsMono NF",
            Path::new("/usr/share/fonts/TTF/custom.otf")
        ));
        assert!(is_nerd_font_candidate(
            "OpenMono Nerd",
            Path::new("/home/user/.local/share/fonts/OpenMonoNerd-Regular.ttf")
        ));
        assert!(is_nerd_font_candidate(
            "Symbols Nerd Font",
            Path::new("/usr/share/fonts/TTF/SymbolsNerdFont-Regular.ttf")
        ));
        assert!(is_nerd_font_candidate(
            "",
            Path::new("/usr/share/fonts/TTF/CaskaydiaMonoNerdFont-Regular.ttf")
        ));

        // Non-Nerd fonts and unsupported web formats are rejected.
        assert!(!is_nerd_font_candidate(
            "JetBrains Mono",
            Path::new("/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf")
        ));
        assert!(!is_nerd_font_candidate(
            "omarchy",
            Path::new("/usr/share/fonts/omarchy/omarchy.ttf")
        ));
        assert!(!is_nerd_font_candidate(
            "FiraCode Nerd Font",
            Path::new("/usr/share/fonts/woff2/FiraCodeNerdFont.woff2")
        ));
    }

    #[test]
    fn parses_fontconfig_tab_delimited_output_cleanly() {
        let raw = "\
FiraCode Nerd Font\tRegular\t/usr/share/fonts/TTF/FiraCodeNerdFont-Regular.ttf
JetBrainsMono Nerd Font,JetBrainsMono NF\tBold\t/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf
malformed-line-without-tabs
\tRegular\t/missing/family.ttf
";
        let parsed = parse_fc_output(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].family, "FiraCode Nerd Font");
        assert_eq!(parsed[0].style, "Regular");
        assert_eq!(
            parsed[0].path,
            PathBuf::from("/usr/share/fonts/TTF/FiraCodeNerdFont-Regular.ttf")
        );
        assert_eq!(parsed[1].family, "JetBrainsMono Nerd Font,JetBrainsMono NF");
        assert_eq!(parsed[1].style, "Bold");
    }

    #[test]
    fn prefers_user_monospace_nerd_font_when_configured() {
        let preferred = cand(
            "FiraCode Nerd Font",
            "Regular",
            "/usr/share/fonts/TTF/FiraCodeNerdFont-Regular.ttf",
        );
        let candidates = vec![
            cand(
                "JetBrainsMono Nerd Font,JetBrainsMono NF",
                "Regular",
                "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
            ),
            preferred.clone(),
        ];

        let chosen = select_best_nerd_font(Some(&preferred), &candidates).expect("nerd font");
        assert_eq!(chosen.family, "FiraCode Nerd Font");
        assert_eq!(chosen.path, preferred.path);
    }

    #[test]
    fn falls_back_deterministically_when_monospace_is_not_a_nerd_font() {
        let non_nerd_mono = cand(
            "Liberation Mono",
            "Regular",
            "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
        );
        let candidates = vec![
            cand(
                "OpenMono Nerd",
                "Regular",
                "/fonts/OpenMonoNerd-Regular.ttf",
            ),
            cand(
                "FiraCode Nerd Font,FiraCode Nerd Font Ret",
                "Retina,Regular",
                "/fonts/FiraCodeNerdFont-Retina.ttf",
            ),
            cand(
                "FiraCode Nerd Font Mono",
                "Regular",
                "/fonts/FiraCodeNerdFontMono-Regular.ttf",
            ),
            cand(
                "FiraCode Nerd Font",
                "Bold",
                "/fonts/FiraCodeNerdFont-Bold.ttf",
            ),
            cand(
                "FiraCode Nerd Font",
                "Regular",
                "/fonts/FiraCodeNerdFont-Regular.ttf",
            ),
            cand(
                "Symbols Nerd Font",
                "Regular",
                "/fonts/SymbolsNerdFont-Regular.ttf",
            ),
        ];

        // Prefers standard Regular FiraCode Nerd Font over Retina, Bold, Mono, Symbols, OpenMono.
        let chosen =
            select_best_nerd_font(Some(&non_nerd_mono), &candidates).expect("fallback nerd font");
        assert_eq!(
            chosen.path,
            PathBuf::from("/fonts/FiraCodeNerdFont-Regular.ttf")
        );

        // When JetBrainsMono Nerd Font Regular is also present, it takes top fallback tier.
        let mut with_jb = candidates;
        with_jb.push(cand(
            "JetBrainsMono Nerd Font,JetBrainsMono NF",
            "Italic",
            "/fonts/JetBrainsMonoNerdFont-Italic.ttf",
        ));
        with_jb.push(cand(
            "JetBrainsMono Nerd Font,JetBrainsMono NF",
            "Regular",
            "/fonts/JetBrainsMonoNerdFont-Regular.ttf",
        ));
        let chosen_jb = select_best_nerd_font(None, &with_jb).expect("jb nerd font");
        assert_eq!(
            chosen_jb.path,
            PathBuf::from("/fonts/JetBrainsMonoNerdFont-Regular.ttf")
        );
    }

    #[test]
    fn returns_none_when_no_nerd_fonts_exist_offline() {
        let non_nerd = vec![
            cand("Liberation Mono", "Regular", "/fonts/LiberationMono.ttf"),
            cand("Noto Sans", "Regular", "/fonts/NotoSans-Regular.ttf"),
            cand("omarchy", "Regular", "/fonts/omarchy.ttf"),
        ];
        assert!(select_best_nerd_font(Some(&non_nerd[0]), &non_nerd).is_none());
        assert!(select_best_nerd_font(None, &[]).is_none());
    }

    #[test]
    fn scans_temp_font_directories_for_nerd_font_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nested = dir.path().join("TTF");
        fs::create_dir_all(&nested).expect("mkdir");
        fs::write(nested.join("SymbolsNerdFont-Regular.ttf"), b"fake").expect("write");
        fs::write(nested.join("PlainSans-Regular.ttf"), b"fake").expect("write");
        fs::write(nested.join("IgnoredNerd.woff2"), b"fake").expect("write");

        let scanned = scan_nerd_font_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(scanned.len(), 1);
        assert!(
            scanned[0]
                .path
                .ends_with(Path::new("TTF/SymbolsNerdFont-Regular.ttf"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_nerd_font_dirs_handles_symlink_cycles_without_looping() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).expect("mkdir sub");
        fs::write(sub.join("FiraCodeNerdFont-Regular.ttf"), b"fake").expect("write font");
        // Create mutually recursive and self-referencing directory symlinks.
        std::os::unix::fs::symlink(dir.path(), sub.join("loop-root")).expect("symlink root");
        std::os::unix::fs::symlink(&sub, sub.join("loop-self")).expect("symlink self");

        let scanned = scan_nerd_font_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(scanned.len(), 1);
        assert!(
            scanned[0]
                .path
                .ends_with(Path::new("sub/FiraCodeNerdFont-Regular.ttf"))
        );
    }

    #[test]
    fn select_registered_family_filters_unquotable_and_matches_expected_kind() {
        let multi_ttc = vec![
            "Plain Sans".to_owned(),
            "Bad \"and' Nerd Font".to_owned(),
            "FiraCode Nerd Font".to_owned(),
        ];
        assert_eq!(
            select_registered_family(&multi_ttc, is_nerd_family_name).as_deref(),
            Some("FiraCode Nerd Font")
        );

        let no_nerd = vec!["Plain Sans".to_owned(), "Plain Mono".to_owned()];
        assert!(select_registered_family(&no_nerd, is_nerd_family_name).is_none());

        let omarchy_mix = vec!["Other".to_owned(), "omarchy".to_owned()];
        assert_eq!(
            select_registered_family(&omarchy_mix, |f| {
                f.trim().eq_ignore_ascii_case(OMARCHY_ICON_FONT_FAMILY)
            })
            .as_deref(),
            Some("omarchy")
        );
        assert!(
            select_registered_family(&no_nerd, |f| {
                f.trim().eq_ignore_ascii_case(OMARCHY_ICON_FONT_FAMILY)
            })
            .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn command_stdout_helper_succeeds_fast_and_enforces_timeout() {
        let out = run_command_stdout_with_timeout(
            "/bin/sh",
            &["-c", "printf 'hello\\n'"],
            Duration::from_secs(1),
        );
        assert_eq!(out.as_deref(), Some("hello\n"));

        let start = Instant::now();
        let timed_out = run_command_stdout_with_timeout(
            "/bin/sh",
            &["-c", "sleep 5"],
            Duration::from_millis(80),
        );
        assert!(timed_out.is_none());
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "timed-out subprocess must be killed promptly, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn builds_quoted_deduplicated_css_family_stacks() {
        let (sans, mono) =
            build_shell_family_lists(None, "JetBrains Mono", Some("FiraCode Nerd Font"));
        assert_eq!(sans, "\"JetBrains Mono\", \"FiraCode Nerd Font\"");
        assert_eq!(mono, "\"JetBrains Mono\", \"FiraCode Nerd Font\"");

        // Leading-digit family names are safely CSS-quoted, and duplicates are collapsed.
        let (sans_custom, mono_custom) = build_shell_family_lists(
            Some("IBM Plex Sans"),
            "JetBrains Mono",
            Some("3270 Nerd Font"),
        );
        assert_eq!(
            sans_custom,
            "\"IBM Plex Sans\", \"JetBrains Mono\", \"3270 Nerd Font\""
        );
        assert_eq!(mono_custom, "\"JetBrains Mono\", \"3270 Nerd Font\"");

        let (sans_dup, _) = build_shell_family_lists(
            Some("FiraCode Nerd Font"),
            "JetBrains Mono",
            Some("FiraCode Nerd Font"),
        );
        assert_eq!(sans_dup, "\"FiraCode Nerd Font\", \"JetBrains Mono\"");

        let (sans_none, mono_none) = build_shell_family_lists(None, "JetBrains Mono", None);
        assert_eq!(sans_none, "\"JetBrains Mono\"");
        assert_eq!(mono_none, "\"JetBrains Mono\"");
    }

    #[test]
    fn text_system_shapes_nerd_font_pua_glyphs_without_tofu_when_installed() {
        let fonts = shell_fonts();
        if fonts.nerd_font_path.is_none() {
            // Headless container without any installed Nerd Font: verify graceful fallback stack.
            assert_eq!(fonts.app_families(), strata_kit::fonts::FAMILIES);
            return;
        }

        let mut ts = rune::text::TextSystem::new(strata_kit::fonts::FONTS, fonts.app_families());

        let assert_no_tofu = |ts: &mut rune::text::TextSystem,
                              sample: &str,
                              family: rune::Family,
                              label: &str| {
            let style = rune::TextStyle::new(14.0, 400.0).family(family);
            let layout = ts.layout_rich(sample, &[], style, 1.0, None);
            let mut glyph_ids = Vec::new();
            for line in layout.lines() {
                for item in line.items() {
                    if let rune::text::parley::PositionedLayoutItem::GlyphRun(gr) = item {
                        for glyph in gr.positioned_glyphs() {
                            glyph_ids.push(glyph.id);
                        }
                    }
                }
            }
            assert!(
                !glyph_ids.is_empty(),
                "{label}: expected shaped glyphs for {sample:?}"
            );
            assert!(
                glyph_ids.iter().all(|&id| id != 0),
                "{label}: found .notdef tofu glyph (id 0) for {sample:?} in family {family:?}: {glyph_ids:?}"
            );
        };

        // 1. Dedicated Nerd Font icon glyphs (bar icons, weather hero/forecast, network, battery)
        for (label, glyph) in [
            ("elsewhen globe", "\u{f01e7}"),
            ("key-visualizer", "\u{f030c}"),
            ("weather sun", "\u{e30d}"),
            ("weather cloud", "\u{e33d}"),
            ("wifi icon", "󰤨"),
            ("battery icon", "󰁹"),
            ("workspace dwindle", "󱓻"),
        ] {
            assert_no_tofu(
                &mut ts,
                glyph,
                rune::Family::Named(fonts.nerd_family),
                label,
            );
            assert_no_tofu(&mut ts, glyph, rune::Family::Sans, label);
        }

        // 2. Mixed UI text containing PUA glyphs (weather pin, elsewhen pin, workspace, wifi lock)
        for (label, sample) in [
            ("weather pin", "\u{f041} PILOT POINT"),
            ("elsewhen pin", "\u{f041} Chicago"),
            ("wifi lock", "HomeWiFi 󰌾"),
            ("workspace glyph", "󱓻"),
        ] {
            assert_no_tofu(&mut ts, sample, rune::Family::Sans, label);
            assert_no_tofu(&mut ts, sample, rune::Family::Mono, label);
        }

        // 2b. Verify mixed string splits cleanly across Nerd Font (for PUA) and JetBrains Mono (for Latin).
        let mixed_layout = ts.layout_rich(
            "\u{f041} PILOT POINT",
            &[],
            rune::TextStyle::new(14.0, 400.0).family(rune::Family::Sans),
            1.0,
            None,
        );
        let run_count = mixed_layout
            .lines()
            .flat_map(|line| line.items())
            .filter(|item| matches!(item, rune::text::parley::PositionedLayoutItem::GlyphRun(_)))
            .count();
        assert!(
            run_count >= 2,
            "expected mixed PUA + Latin text to produce at least 2 glyph runs (Nerd Font + JetBrains Mono), got {run_count}"
        );

        // 2c. Custom UI font selection via Unified Settings still preserves the Nerd Font fallback.
        let (custom_sans, custom_mono) = fonts.families_with_custom_ui(Some("IBM Plex Sans"));
        assert!(
            custom_sans.contains(fonts.nerd_family),
            "custom UI sans stack must preserve Nerd Font fallback: {custom_sans}"
        );
        assert!(
            custom_mono.contains(fonts.nerd_family),
            "custom UI mono stack must preserve Nerd Font fallback: {custom_mono}"
        );
        let mut custom_ts =
            rune::text::TextSystem::new(strata_kit::fonts::FONTS, (&custom_sans, &custom_mono));
        assert_no_tofu(
            &mut custom_ts,
            "\u{f041} Chicago",
            rune::Family::Sans,
            "custom UI sans with Nerd fallback",
        );

        // 3. Omarchy custom icon font still resolves \u{e900} cleanly when installed, and does NOT
        //    pollute default Family::Sans or Family::Mono fallback stacks.
        if Path::new("/usr/share/fonts/omarchy/omarchy.ttf").is_file() {
            let style = rune::TextStyle::new(14.0, 400.0)
                .family(rune::Family::Named(OMARCHY_ICON_FONT_FAMILY));
            let layout = ts.layout_rich("\u{e900}", &[], style, 1.0, None);
            let resolved =
                rune::text::resolved_family_of(&rune::text::TextLayout::Single(layout.clone()));
            assert_eq!(resolved.as_deref(), Some(OMARCHY_ICON_FONT_FAMILY));
            assert_no_tofu(
                &mut ts,
                "\u{e900}",
                rune::Family::Named(OMARCHY_ICON_FONT_FAMILY),
                "omarchy logo",
            );

            for fam in [rune::Family::Sans, rune::Family::Mono] {
                let default_layout = ts.layout_rich(
                    "\u{e900}",
                    &[],
                    rune::TextStyle::new(14.0, 400.0).family(fam),
                    1.0,
                    None,
                );
                let default_resolved =
                    rune::text::resolved_family_of(&rune::text::TextLayout::Single(default_layout));
                assert_ne!(
                    default_resolved.as_deref(),
                    Some(OMARCHY_ICON_FONT_FAMILY),
                    "omarchy icon font must not pollute {fam:?} fallback stack"
                );
            }
        }

        // 4. Explicit FiraCode Nerd Font regression check (mirrors Omarchy user fontconfig override).
        let fira_path = Path::new("/usr/share/fonts/TTF/FiraCodeNerdFont-Regular.ttf");
        if fira_path.is_file()
            && let Some(fira_family) = register_nerd_font_file(fira_path)
        {
            let (fira_sans, fira_mono) =
                build_shell_family_lists(None, strata_kit::fonts::FAMILY, Some(&fira_family));
            let mut fira_ts =
                rune::text::TextSystem::new(strata_kit::fonts::FONTS, (&fira_sans, &fira_mono));
            assert_no_tofu(
                &mut fira_ts,
                "\u{f01e7}",
                rune::Family::Named(Box::leak(fira_family.into_boxed_str())),
                "FiraCode Nerd Font explicit icon",
            );
            assert_no_tofu(
                &mut fira_ts,
                "\u{f041} PILOT POINT 󱓻",
                rune::Family::Sans,
                "FiraCode Nerd Font fallback in Sans",
            );
        }
    }
}
