#[cfg(target_os = "macos")]
use parking_lot::Mutex;
use slipstream_core::{
    canonicalize_app_name_for_signature, is_reserved_non_activatable_app_target,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::LazyLock;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledAppEntry {
    pub display_name: String,
    pub bundle_stem: String,
    pub bundle_path: String,
    pub bundle_id: Option<String>,
    pub executable: Option<String>,
    pub is_ios_wrapped: bool,
}

impl InstalledAppEntry {
    /// All canonical identifiers that may refer to this installed app in prompts,
    /// `open_app` directives, or macOS `CGWindowList` owner names.
    pub fn canonical_aliases(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |raw: &str| {
            let c = canonicalize_app_name_for_signature(raw);
            if !c.is_empty() && !out.contains(&c) {
                out.push(c);
            }
        };
        push(&self.display_name);
        push(&self.bundle_stem);
        if let Some(ref exe) = self.executable {
            push(exe);
        }
        if let Some(ref bid) = self.bundle_id {
            push(bid);
        }
        out
    }

    pub fn matches_canonical(&self, canonical_query: &str) -> bool {
        if canonical_query.is_empty() {
            return false;
        }
        self.canonical_aliases()
            .iter()
            .any(|alias| alias == canonical_query)
    }

    /// Compact, prompt-safe display label with the exact launchable app name quoted
    /// separately from metadata (e.g. `"Sleeper" (iOS app on Mac)`).
    pub fn prompt_label(&self) -> String {
        let mut meta = Vec::new();
        if !self.bundle_stem.eq_ignore_ascii_case(&self.display_name) {
            meta.push(format!("bundle: {}", self.bundle_stem));
        }
        if self.is_ios_wrapped {
            meta.push("iOS app on Mac".to_string());
        }
        if meta.is_empty() {
            format!("\"{}\"", self.display_name)
        } else {
            format!("\"{}\" ({})", self.display_name, meta.join(", "))
        }
    }

    pub fn is_reserved_control_app(&self) -> bool {
        if is_reserved_non_activatable_app_target(&self.display_name)
            || is_reserved_non_activatable_app_target(&self.bundle_stem)
        {
            return true;
        }
        if let Some(ref exe) = self.executable
            && is_reserved_non_activatable_app_target(exe)
        {
            return true;
        }
        if let Some(ref bid) = self.bundle_id
            && (is_reserved_non_activatable_app_target(bid)
                || bid.to_ascii_lowercase().contains("slipstream"))
        {
            return true;
        }
        false
    }
}

#[cfg(target_os = "macos")]
const CATALOG_TTL: Duration = Duration::from_secs(60);

#[cfg(target_os = "macos")]
type CachedAppCatalog = Option<(Instant, Vec<InstalledAppEntry>)>;

#[cfg(target_os = "macos")]
static INSTALLED_APPS_CACHE: LazyLock<Mutex<CachedAppCatalog>> = LazyLock::new(|| Mutex::new(None));

fn sanitize_plist_text(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(80)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

#[derive(Debug, Default)]
struct BundlePlistMeta {
    display_name: Option<String>,
    bundle_name: Option<String>,
    bundle_id: Option<String>,
    executable: Option<String>,
}

/// Pure-Rust XML plist string extractor (used on Linux/tests and as fallback for XML plists).
fn parse_xml_plist_meta(bytes: &[u8]) -> Option<BundlePlistMeta> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.contains("<plist") {
        return None;
    }
    let extract = |key: &str| -> Option<String> {
        let needle = format!("<key>{key}</key>");
        let idx = text.find(&needle)?;
        let rest = &text[idx + needle.len()..];
        let s_start = rest.find("<string>")?;
        // Ensure we didn't skip past another `<key>` before `<string>`
        if let Some(next_key) = rest.find("<key>")
            && next_key < s_start
        {
            return None;
        }
        let val_rest = &rest[s_start + "<string>".len()..];
        let s_end = val_rest.find("</string>")?;
        let raw = &val_rest[..s_end];
        let unescaped = raw
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'");
        sanitize_plist_text(&unescaped)
    };
    Some(BundlePlistMeta {
        display_name: extract("CFBundleDisplayName"),
        bundle_name: extract("CFBundleName"),
        bundle_id: extract("CFBundleIdentifier"),
        executable: extract("CFBundleExecutable"),
    })
}

fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.len() as u64 > max_bytes {
        return None;
    }
    Some(buf)
}

#[cfg(target_os = "macos")]
fn read_plist_meta_macos(path: &Path) -> Option<BundlePlistMeta> {
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataCreate(
            allocator: *const c_void,
            bytes: *const u8,
            length: isize,
        ) -> *const c_void;
        fn CFPropertyListCreateWithData(
            allocator: *const c_void,
            data: *const c_void,
            options: usize,
            format: *mut usize,
            error: *mut *const c_void,
        ) -> *const c_void;
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFStringGetTypeID() -> usize;
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> *const c_void;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut i8,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    let bytes = read_bounded_regular_file(path, 2 * 1024 * 1024)?;
    if (bytes.starts_with(b"<?xml") || bytes.starts_with(b"<plist"))
        && let Some(meta) = parse_xml_plist_meta(&bytes)
    {
        return Some(meta);
    }

    unsafe {
        let cf_data = CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize);
        if cf_data.is_null() {
            return None;
        }
        let mut err: *const c_void = std::ptr::null();
        let plist = CFPropertyListCreateWithData(
            std::ptr::null(),
            cf_data,
            0, // kCFPropertyListImmutable
            std::ptr::null_mut(),
            &mut err,
        );
        CFRelease(cf_data);
        if !err.is_null() {
            CFRelease(err);
        }
        if plist.is_null() {
            return None;
        }
        if CFGetTypeID(plist) != CFDictionaryGetTypeID() {
            CFRelease(plist);
            return None;
        }

        let get_str = |key: &str| -> Option<String> {
            let cf_key = CFStringCreateWithBytes(
                std::ptr::null(),
                key.as_ptr(),
                key.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                0,
            );
            if cf_key.is_null() {
                return None;
            }
            let val = CFDictionaryGetValue(plist, cf_key);
            CFRelease(cf_key);
            if val.is_null() || CFGetTypeID(val) != CFStringGetTypeID() {
                return None;
            }
            let mut buf = [0u8; 256];
            let ok = CFStringGetCString(
                val,
                buf.as_mut_ptr().cast::<i8>(),
                buf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            );
            if ok == 0 {
                return None;
            }
            let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let s = std::str::from_utf8(&buf[..nul]).ok()?;
            sanitize_plist_text(s)
        };

        let meta = BundlePlistMeta {
            display_name: get_str("CFBundleDisplayName"),
            bundle_name: get_str("CFBundleName"),
            bundle_id: get_str("CFBundleIdentifier"),
            executable: get_str("CFBundleExecutable"),
        };
        CFRelease(plist);
        Some(meta)
    }
}

#[cfg(not(target_os = "macos"))]
fn read_plist_meta_macos(path: &Path) -> Option<BundlePlistMeta> {
    let bytes = read_bounded_regular_file(path, 2 * 1024 * 1024)?;
    parse_xml_plist_meta(&bytes)
}

pub fn inspect_app_bundle(bundle_path: &Path) -> Option<InstalledAppEntry> {
    let file_name = bundle_path.file_name()?.to_str()?;
    let stem = file_name.strip_suffix(".app")?.trim();
    let stem = sanitize_plist_text(stem)?;

    let contents_plist = bundle_path.join("Contents/Info.plist");
    let wrapped_plist = bundle_path.join("WrappedBundle/Info.plist");

    let (meta, is_ios_wrapped) = if contents_plist.is_file() {
        (read_plist_meta_macos(&contents_plist).unwrap_or_default(), false)
    } else if wrapped_plist.is_file() {
        (read_plist_meta_macos(&wrapped_plist).unwrap_or_default(), true)
    } else {
        // Finder alias or non-standard wrapper (e.g. `/Applications/Slipstream.app` alias file):
        // still record the bundle stem cleanly.
        (BundlePlistMeta::default(), false)
    };

    let display_name = meta
        .display_name
        .or(meta.bundle_name)
        .unwrap_or_else(|| stem.clone());

    Some(InstalledAppEntry {
        display_name,
        bundle_stem: stem,
        bundle_path: bundle_path.to_string_lossy().into_owned(),
        bundle_id: meta.bundle_id,
        executable: meta.executable,
        is_ios_wrapped,
    })
}

pub fn scan_app_directories(roots: &[PathBuf]) -> Vec<InstalledAppEntry> {
    let mut entries = Vec::new();
    let mut seen_paths = HashSet::new();

    for root in roots {
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        for item in rd.flatten() {
            let path = item.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if name.ends_with(".app") {
                let key = path.to_string_lossy().to_ascii_lowercase();
                if seen_paths.insert(key)
                    && let Some(app) = inspect_app_bundle(&path)
                {
                    entries.push(app);
                }
            } else if path.is_dir() {
                // Scan one subfolder level (e.g. `/Applications/Utilities`, `/Applications/Setapp`).
                let Ok(sub_rd) = std::fs::read_dir(&path) else {
                    continue;
                };
                for sub_item in sub_rd.flatten() {
                    let sub_path = sub_item.path();
                    if sub_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| !n.starts_with('.') && n.ends_with(".app"))
                    {
                        let key = sub_path.to_string_lossy().to_ascii_lowercase();
                        if seen_paths.insert(key)
                            && let Some(app) = inspect_app_bundle(&sub_path)
                        {
                            entries.push(app);
                        }
                    }
                }
            }
        }
    }

    entries.sort_by(|a, b| {
        a.display_name
            .to_ascii_lowercase()
            .cmp(&b.display_name.to_ascii_lowercase())
            .then_with(|| a.bundle_path.cmp(&b.bundle_path))
    });
    entries
}

#[cfg(target_os = "macos")]
fn default_macos_app_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
    ];
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        roots.insert(1, PathBuf::from(home).join("Applications"));
    }
    roots
}

pub fn discover_installed_apps_cached() -> Vec<InstalledAppEntry> {
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
    #[cfg(target_os = "macos")]
    {
        {
            let guard = INSTALLED_APPS_CACHE.lock();
            if let Some((at, ref list)) = *guard
                && at.elapsed() < CATALOG_TTL
            {
                return list.clone();
            }
        }
        let scanned = scan_app_directories(&default_macos_app_roots());
        let mut guard = INSTALLED_APPS_CACHE.lock();
        *guard = Some((Instant::now(), scanned.clone()));
        scanned
    }
}

fn strip_prompt_annotations(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        if let Some(idx) = s.rfind(" (")
            && s.ends_with(')')
        {
            s = s[..idx].trim_end();
            continue;
        }
        if let Some(idx) = s.rfind(" [")
            && s.ends_with(']')
        {
            s = s[..idx].trim_end();
            continue;
        }
        break;
    }
    s.trim_matches('"').trim()
}

pub fn resolve_installed_app_in(
    query: &str,
    catalog: &[InstalledAppEntry],
) -> Option<InstalledAppEntry> {
    let stripped = strip_prompt_annotations(query);
    let want_canon = canonicalize_app_name_for_signature(stripped);
    if want_canon.is_empty() {
        return None;
    }
    // 1. Exact canonical match on display name, stem, executable, or bundle ID.
    if let Some(found) = catalog
        .iter()
        .find(|app| !app.is_reserved_control_app() && app.matches_canonical(&want_canon))
    {
        return Some(found.clone());
    }
    // 2. Compact alphanumeric match (e.g., "vscode" -> "VS Code", "digitalocean" -> "Digital Ocean").
    let want_compact = compact_alnum(stripped);
    if want_compact.len() >= 3
        && let Some(found) = catalog.iter().find(|app| {
            !app.is_reserved_control_app()
                && (compact_alnum(&app.display_name) == want_compact
                    || compact_alnum(&app.bundle_stem) == want_compact)
        })
    {
        return Some(found.clone());
    }
    None
}

pub fn resolve_installed_app(query: &str) -> Option<InstalledAppEntry> {
    let catalog = discover_installed_apps_cached();
    resolve_installed_app_in(query, &catalog)
}

fn compact_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn tokenize_alnum(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_prompt_stopword(tok: &str) -> bool {
    matches!(
        tok,
        "the"
            | "and"
            | "for"
            | "with"
            | "from"
            | "into"
            | "onto"
            | "that"
            | "this"
            | "these"
            | "those"
            | "open"
            | "launch"
            | "start"
            | "switch"
            | "show"
            | "tell"
            | "check"
            | "find"
            | "read"
            | "look"
            | "see"
            | "get"
            | "how"
            | "what"
            | "where"
            | "when"
            | "who"
            | "why"
            | "are"
            | "was"
            | "were"
            | "doing"
            | "app"
            | "apps"
            | "application"
            | "window"
            | "screen"
            | "file"
            | "text"
            | "page"
            | "tab"
            | "team"
            | "week"
            | "weeks"
            | "progress"
            | "please"
            | "could"
            | "would"
            | "should"
            | "help"
            | "can"
            | "you"
            | "your"
            | "our"
            | "his"
            | "her"
            | "their"
            | "about"
            | "working"
            | "specific"
            | "update"
            | "make"
            | "create"
            | "save"
            | "copy"
            | "click"
            | "type"
            | "play"
            | "game"
            | "new"
            | "all"
            | "not"
            | "but"
            | "out"
    )
}

/// Scores installed macOS apps against a user's natural-language prompt so the planner
/// immediately knows which installed apps match (including iOS-on-Mac `WrappedBundle` apps
/// and display-name aliases like `eero` -> `EeroProduction.app`).
pub fn match_installed_apps_in(
    prompt: &str,
    catalog: &[InstalledAppEntry],
    max_results: usize,
) -> Vec<InstalledAppEntry> {
    if max_results == 0 || prompt.trim().is_empty() || catalog.is_empty() {
        return Vec::new();
    }
    let prompt_tokens = tokenize_alnum(prompt);
    let prompt_joined = format!(" {} ", prompt_tokens.join(" "));
    let prompt_sig_tokens: HashSet<&str> = prompt_tokens
        .iter()
        .map(String::as_str)
        .filter(|t| t.len() >= 3 && !is_prompt_stopword(t))
        .collect();
    let prompt_compact_words: HashSet<String> = prompt_tokens
        .iter()
        .filter(|t| t.len() >= 4 && !is_prompt_stopword(t))
        .cloned()
        .collect();

    if prompt_sig_tokens.is_empty() {
        return Vec::new();
    }

    let mut scored: Vec<(u32, &InstalledAppEntry)> = Vec::new();
    for app in catalog {
        if app.is_reserved_control_app() {
            continue;
        }
        let mut best_score = 0u32;
        for name in [&app.display_name, &app.bundle_stem] {
            let name_tokens = tokenize_alnum(name);
            if name_tokens.is_empty() {
                continue;
            }
            let phrase = format!(" {} ", name_tokens.join(" "));
            let meaningful_name_tokens: Vec<&str> = name_tokens
                .iter()
                .map(String::as_str)
                .filter(|t| t.len() >= 3 && !is_prompt_stopword(t))
                .collect();

            // Exact whole-phrase match (e.g. "sleeper", "google chrome", "eero", "the tower")
            if !meaningful_name_tokens.is_empty() && prompt_joined.contains(&phrase) {
                best_score = best_score.max(100 + (name_tokens.len() as u32 * 5));
                continue;
            }

            // Compact name match (e.g. "textedit", "digitalocean", "whatsapp")
            let name_compact = compact_alnum(name);
            if name_compact.len() >= 4 && prompt_compact_words.contains(&name_compact) {
                best_score = best_score.max(95);
                continue;
            }

            // Multi-word / partial token overlap (only on distinctive non-stopword tokens >= 4 chars)
            let overlap = meaningful_name_tokens
                .iter()
                .filter(|t| t.len() >= 4 && prompt_sig_tokens.contains(**t))
                .count();
            if overlap > 0 {
                let ratio_bonus = if overlap == meaningful_name_tokens.len() {
                    30
                } else {
                    0
                };
                best_score = best_score.max(50 + (overlap as u32 * 10) + ratio_bonus);
            }
        }
        if best_score > 0 {
            scored.push((best_score, app));
        }
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            a.1.display_name
                .to_ascii_lowercase()
                .cmp(&b.1.display_name.to_ascii_lowercase())
        })
    });
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, app)| app.clone())
        .collect()
}

pub fn match_installed_apps_for_prompt(prompt: &str, max_results: usize) -> Vec<InstalledAppEntry> {
    let catalog = discover_installed_apps_cached();
    match_installed_apps_in(prompt, &catalog, max_results)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_catalog() -> Vec<InstalledAppEntry> {
        vec![
            InstalledAppEntry {
                display_name: "Sleeper".into(),
                bundle_stem: "Sleeper".into(),
                bundle_path: "/Applications/Sleeper.app".into(),
                bundle_id: Some("com.blitzstudios.sleeperbot".into()),
                executable: Some("Sleeper".into()),
                is_ios_wrapped: true,
            },
            InstalledAppEntry {
                display_name: "eero".into(),
                bundle_stem: "EeroProduction".into(),
                bundle_path: "/Applications/EeroProduction.app".into(),
                bundle_id: Some("com.eero.eero-ios".into()),
                executable: Some("EeroProduction".into()),
                is_ios_wrapped: true,
            },
            InstalledAppEntry {
                display_name: "Google Chrome".into(),
                bundle_stem: "Google Chrome".into(),
                bundle_path: "/Applications/Google Chrome.app".into(),
                bundle_id: Some("com.google.Chrome".into()),
                executable: Some("Google Chrome".into()),
                is_ios_wrapped: false,
            },
            InstalledAppEntry {
                display_name: "Slipstream".into(),
                bundle_stem: "Slipstream".into(),
                bundle_path: "/Applications/Slipstream.app".into(),
                bundle_id: Some("dev.slipstream.app".into()),
                executable: Some("Slipstream".into()),
                is_ios_wrapped: false,
            },
        ]
    }

    #[test]
    fn matches_ios_wrapped_display_names_and_excludes_slipstream() {
        let cat = sample_catalog();
        let m1 = match_installed_apps_in(
            "Open up the sleeper app and show me how my weekly league team is doing",
            &cat,
            6,
        );
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].display_name, "Sleeper");
        assert!(m1[0].is_ios_wrapped);

        let m2 = match_installed_apps_in("Open eero and check my Wi-Fi status", &cat, 6);
        assert_eq!(m2.len(), 1);
        assert_eq!(m2[0].bundle_path, "/Applications/EeroProduction.app");

        let m3 = match_installed_apps_in("Open Slipstream settings", &cat, 6);
        assert!(m3.is_empty(), "Slipstream itself must never be matched");
    }

    #[test]
    fn resolves_by_display_name_stem_or_bundle_id() {
        let cat = sample_catalog();
        assert_eq!(
            resolve_installed_app_in("sleeper", &cat)
                .unwrap()
                .bundle_path,
            "/Applications/Sleeper.app"
        );
        assert_eq!(
            resolve_installed_app_in("eero", &cat).unwrap().bundle_path,
            "/Applications/EeroProduction.app"
        );
        assert_eq!(
            resolve_installed_app_in("com.blitzstudios.sleeperbot", &cat)
                .unwrap()
                .bundle_path,
            "/Applications/Sleeper.app"
        );
        assert_eq!(
            resolve_installed_app_in("\"Sleeper\" (iOS app on Mac)", &cat)
                .unwrap()
                .bundle_path,
            "/Applications/Sleeper.app"
        );
        assert_eq!(
            resolve_installed_app_in("eero [EeroProduction] (iOS app on Mac)", &cat)
                .unwrap()
                .bundle_path,
            "/Applications/EeroProduction.app"
        );
        assert!(resolve_installed_app_in("Slipstream", &cat).is_none());
        let renamed_slipstream = vec![InstalledAppEntry {
            display_name: "Helper".into(),
            bundle_stem: "Helper".into(),
            bundle_path: "/Applications/Helper.app".into(),
            bundle_id: Some("dev.slipstream.app".into()),
            executable: Some("Slipstream".into()),
            is_ios_wrapped: false,
        }];
        assert!(resolve_installed_app_in("Helper", &renamed_slipstream).is_none());
        assert!(match_installed_apps_in("Open Helper", &renamed_slipstream, 5).is_empty());
    }

    #[test]
    fn inspects_standard_and_ios_wrapped_bundles_on_disk() {
        let tmp = std::env::temp_dir().join(format!("slipstream_appcat_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let ios_app = tmp.join("EeroProduction.app/WrappedBundle");
        std::fs::create_dir_all(&ios_app).unwrap();
        std::fs::write(
            ios_app.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleDisplayName</key><string>eero</string>
  <key>CFBundleIdentifier</key><string>com.eero.eero-ios</string>
  <key>CFBundleExecutable</key><string>EeroProduction</string>
</dict></plist>"#,
        )
        .unwrap();

        let scanned = scan_app_directories(std::slice::from_ref(&tmp));
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].display_name, "eero");
        assert_eq!(scanned[0].bundle_stem, "EeroProduction");
        assert!(scanned[0].is_ios_wrapped);
        assert_eq!(
            scanned[0].bundle_id.as_deref(),
            Some("com.eero.eero-ios")
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
