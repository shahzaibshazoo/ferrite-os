//! Installed application registry, settings pages, recent files and file-type handlers.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use fe_theme::app_icon_names;
use fe_ulib::{Errno, fs, path};
use fe_util::config::Config;

use crate::config::{join_under_root, read_bounded_text};
use crate::ipc::split_exec_line;

/// Maximum `.conf` file size read when scanning application descriptors.
const MAX_APP_CONF_BYTES: usize = 32 * 1024;
/// Maximum number of installed applications retained in the registry.
const MAX_APPS: usize = 256;

/// Built-in default application definitions shipped in `user/desktop/share/applications/`.
pub const BUILTIN_APPS: &[(&str, &str)] = &[
    (
        "terminal",
        include_str!("../share/applications/terminal.conf"),
    ),
    ("files", include_str!("../share/applications/files.conf")),
    (
        "textedit",
        include_str!("../share/applications/textedit.conf"),
    ),
    (
        "settings",
        include_str!("../share/applications/settings.conf"),
    ),
    (
        "monitor",
        include_str!("../share/applications/monitor.conf"),
    ),
    (
        "calculator",
        include_str!("../share/applications/calculator.conf"),
    ),
    ("clock", include_str!("../share/applications/clock.conf")),
    ("viewer", include_str!("../share/applications/viewer.conf")),
    ("paint", include_str!("../share/applications/paint.conf")),
    ("mines", include_str!("../share/applications/mines.conf")),
    ("snake", include_str!("../share/applications/snake.conf")),
    ("blocks", include_str!("../share/applications/blocks.conf")),
    ("help", include_str!("../share/applications/help.conf")),
];

/// Built-in default file handler table shipped in `user/desktop/share/handlers.conf`.
pub const BUILTIN_HANDLERS: &str = include_str!("../share/handlers.conf");

/// One application entry loaded from `/usr/share/applications/*.conf` or `~/.local/share/applications/*.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    /// Stable identifier derived from the `.conf` file stem (such as `terminal`).
    pub id: String,
    /// Human-readable application name.
    pub name: String,
    /// Command line to launch the application (such as `/bin/games mines`).
    pub exec: String,
    /// Application icon name known to `fe-theme` (falls back to `generic`).
    pub icon: String,
    /// Broad category (`System`, `Utilities`, `Development`, `Graphics`, `Games`).
    pub category: String,
    /// Additional search keywords.
    pub keywords: Vec<String>,
}

impl AppEntry {
    /// Parses one `.conf` application descriptor with identifier `id`.
    pub fn parse(id: &str, text: &str) -> Option<AppEntry> {
        let clean_id = sanitize_single_line(id, 64).to_ascii_lowercase();
        if clean_id.is_empty() {
            return None;
        }
        let cfg = Config::parse(text);
        let name = sanitize_single_line(cfg.get("name")?, 128);
        let exec = sanitize_single_line(cfg.get("exec")?, 512);
        if name.is_empty() || split_exec_line(&exec).is_none() {
            return None;
        }
        let raw_icon = cfg.str_or("icon", &clean_id);
        let icon = normalize_app_icon(raw_icon);
        let category = sanitize_single_line(cfg.str_or("category", "Utilities"), 64);
        let keywords: Vec<String> = cfg
            .list("keywords")
            .into_iter()
            .map(|k| sanitize_single_line(k, 64))
            .filter(|k| !k.is_empty())
            .take(32)
            .collect();
        Some(AppEntry {
            id: clean_id,
            name,
            exec,
            icon,
            category: if category.is_empty() {
                String::from("Utilities")
            } else {
                category
            },
            keywords,
        })
    }

    /// Returns the program path and argument vector for launching this application.
    pub fn command_parts(&self) -> Option<(String, Vec<String>)> {
        split_exec_line(&self.exec)
    }

    /// True if `app_id` (such as `org.ferrite.terminal` or `terminal`) matches this entry.
    pub fn matches_app_id(&self, app_id: &str) -> bool {
        let needle = app_id.trim().to_ascii_lowercase();
        if needle == self.id {
            return true;
        }
        if let Some(tail) = needle.rsplit('.').next()
            && tail == self.id
        {
            return true;
        }
        false
    }
}

/// Settings page shortcut surfaced in the launcher search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsPage {
    /// Stable identifier (such as `appearance`).
    pub id: String,
    /// Display title shown in launcher search results.
    pub title: String,
    /// Command line executed when opened.
    pub exec: String,
    /// Search keywords.
    pub keywords: Vec<String>,
}

/// Recent file shortcut surfaced in the launcher search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentFile {
    /// Display filename.
    pub name: String,
    /// Absolute path on disk.
    pub path: String,
}

/// Registry of installed applications, settings pages and recent files.
#[derive(Clone, Debug, Default)]
pub struct AppRegistry {
    apps: Vec<AppEntry>,
    settings_pages: Vec<SettingsPage>,
    recent_files: Vec<RecentFile>,
}

impl AppRegistry {
    /// Builds the registry from the built-in Ferrite applications and default settings pages.
    pub fn builtin() -> AppRegistry {
        let mut apps = Vec::with_capacity(BUILTIN_APPS.len());
        for &(id, text) in BUILTIN_APPS {
            if let Some(entry) = AppEntry::parse(id, text) {
                apps.push(entry);
            }
        }
        AppRegistry {
            apps,
            settings_pages: default_settings_pages(),
            recent_files: Vec::new(),
        }
    }

    /// Loads applications from `<root>/usr/share/applications` and `<home>/.local/share/applications`.
    /// User entries override system entries with the same id. Built-in defaults fill in if no
    /// directory exists on disk.
    pub fn load(root_dir: &str, home_dir: Option<&str>) -> AppRegistry {
        let mut by_id: BTreeMap<String, AppEntry> = BTreeMap::new();
        let sys_dir = join_under_root(root_dir, "/usr/share/applications");
        let mut loaded_any = load_dir_into(&sys_dir, &mut by_id);

        if let Some(home) = home_dir {
            let user_dir = path::join(home, ".local/share/applications");
            if load_dir_into(&user_dir, &mut by_id) {
                loaded_any = true;
            }
        }

        if !loaded_any {
            return AppRegistry::builtin();
        }

        let apps: Vec<AppEntry> = by_id.into_values().take(MAX_APPS).collect();
        AppRegistry {
            apps,
            settings_pages: default_settings_pages(),
            recent_files: Vec::new(),
        }
    }

    /// All registered applications in stable order.
    pub fn apps(&self) -> &[AppEntry] {
        &self.apps
    }

    /// Registered settings pages.
    pub fn settings_pages(&self) -> &[SettingsPage] {
        &self.settings_pages
    }

    /// Recorded recent files.
    pub fn recent_files(&self) -> &[RecentFile] {
        &self.recent_files
    }

    /// Registers or replaces an application entry by id.
    pub fn insert(&mut self, entry: AppEntry) {
        if let Some(existing) = self.apps.iter_mut().find(|a| a.id == entry.id) {
            *existing = entry;
        } else if self.apps.len() < MAX_APPS {
            self.apps.push(entry);
        }
    }

    /// Records a recently opened file (deduplicated, newest first, bounded to 24 entries).
    pub fn record_recent_file(&mut self, file_path: &str) {
        let clean_path = sanitize_single_line(file_path, fe_display::MAX_PATH);
        if clean_path.is_empty() {
            return;
        }
        let name = path::file_name(&clean_path)
            .unwrap_or(&clean_path)
            .to_string();
        self.recent_files.retain(|r| r.path != clean_path);
        self.recent_files.insert(
            0,
            RecentFile {
                name,
                path: clean_path,
            },
        );
        self.recent_files.truncate(24);
    }

    /// Finds an application by its short id (such as `terminal`).
    pub fn by_id(&self, id: &str) -> Option<&AppEntry> {
        let needle = id.trim().to_ascii_lowercase();
        self.apps.iter().find(|a| a.id == needle)
    }

    /// Finds an application matching a compositor `app_id` (such as `org.ferrite.terminal`).
    pub fn by_app_id(&self, app_id: &str) -> Option<&AppEntry> {
        self.apps.iter().find(|a| a.matches_app_id(app_id))
    }
}

fn load_dir_into(dir: &str, out: &mut BTreeMap<String, AppEntry>) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut found = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(stem) = name.strip_suffix(".conf") else {
            continue;
        };
        let full = entry.path();
        if let Ok(text) = read_bounded_text(&full, MAX_APP_CONF_BYTES)
            && let Some(app) = AppEntry::parse(stem, &text)
        {
            out.insert(app.id.clone(), app);
            found = true;
        }
    }
    found
}

fn default_settings_pages() -> Vec<SettingsPage> {
    vec![
        SettingsPage {
            id: String::from("appearance"),
            title: String::from("Appearance settings"),
            exec: String::from("/bin/settings appearance"),
            keywords: vec![
                String::from("theme"),
                String::from("accent"),
                String::from("wallpaper"),
                String::from("scale"),
                String::from("dark"),
                String::from("light"),
            ],
        },
        SettingsPage {
            id: String::from("network"),
            title: String::from("Network settings"),
            exec: String::from("/bin/settings network"),
            keywords: vec![
                String::from("ethernet"),
                String::from("ip"),
                String::from("dhcp"),
                String::from("dns"),
            ],
        },
        SettingsPage {
            id: String::from("users"),
            title: String::from("User accounts"),
            exec: String::from("/bin/settings users"),
            keywords: vec![
                String::from("password"),
                String::from("account"),
                String::from("login"),
            ],
        },
        SettingsPage {
            id: String::from("keyboard"),
            title: String::from("Keyboard layout"),
            exec: String::from("/bin/settings keyboard"),
            keywords: vec![String::from("input"), String::from("keymap")],
        },
        SettingsPage {
            id: String::from("time"),
            title: String::from("Date and time"),
            exec: String::from("/bin/settings time"),
            keywords: vec![String::from("clock"), String::from("timezone")],
        },
    ]
}

/// File type handler table loaded from `/usr/share/handlers.conf` and `~/.config/handlers.conf`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandlerTable {
    handlers: BTreeMap<String, String>,
    directory_handler: String,
    default_handler: String,
}

impl HandlerTable {
    /// Parses `handlers.conf` content.
    pub fn parse(text: &str) -> HandlerTable {
        let cfg = Config::parse(text);
        let mut table = HandlerTable {
            handlers: BTreeMap::new(),
            directory_handler: String::from("/bin/files"),
            default_handler: String::from("/bin/textedit"),
        };
        for (key, value) in cfg.section("").entries() {
            let k = key.trim().to_ascii_lowercase();
            let v = sanitize_single_line(value, 512);
            if k.is_empty() || split_exec_line(&v).is_none() {
                continue;
            }
            if k == "directory" {
                table.directory_handler = v;
            } else if k == "default" {
                table.default_handler = v;
            } else {
                table.handlers.insert(k, v);
            }
        }
        table
    }

    /// Returns the built-in default handler table.
    pub fn builtin() -> HandlerTable {
        HandlerTable::parse(BUILTIN_HANDLERS)
    }

    /// Loads system and user handler tables, falling back to [`HandlerTable::builtin`].
    pub fn load(root_dir: &str, home_dir: Option<&str>) -> HandlerTable {
        let mut table = HandlerTable::builtin();
        let sys_file = join_under_root(root_dir, "/usr/share/handlers.conf");
        if let Ok(text) = read_bounded_text(&sys_file, MAX_APP_CONF_BYTES) {
            table.merge(&HandlerTable::parse(&text));
        }
        if let Some(home) = home_dir {
            let user_file = path::join(home, ".config/handlers.conf");
            if let Ok(text) = read_bounded_text(&user_file, MAX_APP_CONF_BYTES) {
                table.merge(&HandlerTable::parse(&text));
            }
        }
        table
    }

    /// Overlays another handler table onto this one.
    pub fn merge(&mut self, other: &HandlerTable) {
        if !other.directory_handler.is_empty() {
            self.directory_handler = other.directory_handler.clone();
        }
        if !other.default_handler.is_empty() {
            self.default_handler = other.default_handler.clone();
        }
        for (k, v) in &other.handlers {
            self.handlers.insert(k.clone(), v.clone());
        }
    }

    /// Resolves the command line to open `target_path` (checking whether it is a directory on disk).
    pub fn resolve(&self, target_path: &str) -> (String, Vec<String>) {
        let is_dir = fs::metadata(target_path).is_ok_and(|m| m.is_dir());
        self.resolve_kind(target_path, is_dir)
    }

    /// Resolves the command line for `target_path` given `is_dir` without touching the filesystem.
    pub fn resolve_kind(&self, target_path: &str, is_dir: bool) -> (String, Vec<String>) {
        let exec = if is_dir {
            self.directory_handler.as_str()
        } else {
            let ext = path::file_name(target_path)
                .and_then(|name| name.rsplit_once('.'))
                .filter(|(stem, _)| !stem.is_empty())
                .map(|(_, ext)| ext.to_ascii_lowercase());
            ext.as_deref()
                .and_then(|e| self.handlers.get(e))
                .map(String::as_str)
                .unwrap_or(self.default_handler.as_str())
        };
        let (program, mut args) =
            split_exec_line(exec).unwrap_or_else(|| (String::from("/bin/textedit"), Vec::new()));
        let safe_target = if target_path.starts_with('-') {
            format!("./{target_path}")
        } else {
            target_path.to_string()
        };
        args.push(safe_target);
        (program, args)
    }

    /// Resolves and launches the handler for `target_path` using `fe_ulib::process::Command`.
    pub fn open_file(&self, target_path: &str) -> fe_ulib::Result<u32> {
        if target_path.trim().is_empty() || target_path.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(Errno::EINVAL);
        }
        let (program, args) = self.resolve(target_path);
        let mut cmd = fe_ulib::process::Command::new(&program);
        cmd.args(args.iter().map(String::as_str));
        let child = cmd.spawn()?;
        Ok(child.id())
    }
}

/// Normalizes an icon identifier against `fe-theme` application icon names, falling back to `generic`.
pub fn normalize_app_icon(name: &str) -> String {
    let trimmed = name.trim().to_ascii_lowercase();
    if app_icon_names().any(|known| known == trimmed) {
        trimmed
    } else {
        String::from("generic")
    }
}

/// Strips control characters and enforces a character length limit for single-line labels.
pub fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut prev_space = true;
    for ch in raw.chars() {
        if count >= max_chars {
            break;
        }
        if ch.is_control() {
            if matches!(ch, '\t' | '\n' | '\r') && !prev_space {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        if ch == ' ' {
            if !prev_space {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            out.push(ch);
            count += 1;
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}
