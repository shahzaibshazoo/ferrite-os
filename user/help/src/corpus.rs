//! Built-in and disk-backed Help corpus plus ranked multi-term search.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_ulib::{fs, path};

use crate::markdown::{Document, parse_markdown};

/// Logical sidebar category for grouping help pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HelpCategory {
    StartHere,
    DesktopAndApps,
    CommandReference,
    NetworkAndRemote,
    Administration,
    Reference,
}

impl HelpCategory {
    pub const ALL: [HelpCategory; 6] = [
        HelpCategory::StartHere,
        HelpCategory::DesktopAndApps,
        HelpCategory::CommandReference,
        HelpCategory::NetworkAndRemote,
        HelpCategory::Administration,
        HelpCategory::Reference,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HelpCategory::StartHere => "Start Here",
            HelpCategory::DesktopAndApps => "Desktop & Files",
            HelpCategory::CommandReference => "Command Reference",
            HelpCategory::NetworkAndRemote => "SSH & Networking",
            HelpCategory::Administration => "System & Recovery",
            HelpCategory::Reference => "About",
        }
    }
}

/// One indexed help page in the corpus.
#[derive(Clone, Debug)]
pub struct HelpPage {
    pub slug: String,
    pub category: HelpCategory,
    pub doc: Document,
    pub source_note: String,
    lower_title: String,
    lower_headings: Vec<String>,
    lower_plain: String,
}

impl HelpPage {
    pub fn from_markdown(
        slug: impl Into<String>,
        category: HelpCategory,
        markdown: &str,
        source_note: impl Into<String>,
    ) -> HelpPage {
        let slug = slug.into();
        let mut doc = parse_markdown(markdown);
        if doc.title.is_empty() {
            doc.title = title_from_slug(&slug);
        }
        let lower_title = doc.title.to_ascii_lowercase();
        let lower_headings = doc
            .headings
            .iter()
            .map(|h| h.to_ascii_lowercase())
            .collect();
        let lower_plain = doc.plain_text.to_ascii_lowercase();
        HelpPage {
            slug,
            category,
            doc,
            source_note: source_note.into(),
            lower_title,
            lower_headings,
            lower_plain,
        }
    }

    pub fn title(&self) -> &str {
        &self.doc.title
    }
}

/// One ranked search hit returned by [`HelpCorpus::search`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub slug: String,
    pub title: String,
    pub category: HelpCategory,
    pub score: u32,
    pub snippet: String,
}

/// Complete searchable library of help pages.
#[derive(Clone, Debug)]
pub struct HelpCorpus {
    pages: Vec<HelpPage>,
}

impl Default for HelpCorpus {
    fn default() -> HelpCorpus {
        HelpCorpus::builtin()
    }
}

impl HelpCorpus {
    /// Builds the 19 embedded help pages compiled from `user/help/share/help/*.md`.
    pub fn builtin() -> HelpCorpus {
        let entries: &[(&str, HelpCategory, &str)] = &[
            (
                "getting-started",
                HelpCategory::StartHere,
                include_str!("../share/help/getting-started.md"),
            ),
            (
                "desktop",
                HelpCategory::DesktopAndApps,
                include_str!("../share/help/desktop.md"),
            ),
            (
                "keyboard-shortcuts",
                HelpCategory::DesktopAndApps,
                include_str!("../share/help/keyboard-shortcuts.md"),
            ),
            (
                "files-and-disks",
                HelpCategory::DesktopAndApps,
                include_str!("../share/help/files-and-disks.md"),
            ),
            (
                "terminal-and-shell",
                HelpCategory::DesktopAndApps,
                include_str!("../share/help/terminal-and-shell.md"),
            ),
            (
                "cmd-files",
                HelpCategory::CommandReference,
                include_str!("../share/help/cmd-files.md"),
            ),
            (
                "cmd-text",
                HelpCategory::CommandReference,
                include_str!("../share/help/cmd-text.md"),
            ),
            (
                "cmd-shell",
                HelpCategory::CommandReference,
                include_str!("../share/help/cmd-shell.md"),
            ),
            (
                "cmd-system",
                HelpCategory::CommandReference,
                include_str!("../share/help/cmd-system.md"),
            ),
            (
                "cmd-network",
                HelpCategory::CommandReference,
                include_str!("../share/help/cmd-network.md"),
            ),
            (
                "cmd-accounts",
                HelpCategory::CommandReference,
                include_str!("../share/help/cmd-accounts.md"),
            ),
            (
                "ssh-and-transfer",
                HelpCategory::NetworkAndRemote,
                include_str!("../share/help/ssh-and-transfer.md"),
            ),
            (
                "remote-desktop",
                HelpCategory::NetworkAndRemote,
                include_str!("../share/help/remote-desktop.md"),
            ),
            (
                "network",
                HelpCategory::NetworkAndRemote,
                include_str!("../share/help/network.md"),
            ),
            (
                "users-and-sudo",
                HelpCategory::Administration,
                include_str!("../share/help/users-and-sudo.md"),
            ),
            (
                "settings",
                HelpCategory::Administration,
                include_str!("../share/help/settings.md"),
            ),
            (
                "updating",
                HelpCategory::Administration,
                include_str!("../share/help/updating.md"),
            ),
            (
                "troubleshooting",
                HelpCategory::Administration,
                include_str!("../share/help/troubleshooting.md"),
            ),
            (
                "about-and-limits",
                HelpCategory::Reference,
                include_str!("../share/help/about-and-limits.md"),
            ),
        ];

        let pages = entries
            .iter()
            .map(|(slug, cat, md)| HelpPage::from_markdown(*slug, *cat, md, "Built-in manual"))
            .collect();
        HelpCorpus { pages }
    }

    /// Loads additional or overriding `.md` pages from `dir` on disk.
    ///
    /// Returns the number of loaded pages or a plain-language error string.
    pub fn merge_from_dir(&mut self, dir: &str) -> Result<usize, String> {
        let entries = fs::read_dir(dir).map_err(|e| {
            format!("Could not open help directory '{dir}': {e}. Showing built-in help pages.")
        })?;

        let mut loaded = 0usize;
        let mut names: Vec<String> = entries
            .into_iter()
            .filter_map(|res| {
                let entry = res.ok()?;
                let name = entry.file_name();
                if name.ends_with(".md") {
                    Some(name)
                } else {
                    None
                }
            })
            .collect();
        names.sort();

        for fname in names {
            let full = path::join(dir, &fname);
            let Ok(text) = fs::read_to_string(&full) else {
                continue;
            };
            let slug = fname.strip_suffix(".md").unwrap_or(&fname).to_string();
            let note = format!("Loaded from {full}");
            if let Some(existing) = self.pages.iter_mut().find(|p| p.slug == slug) {
                let cat = existing.category;
                *existing = HelpPage::from_markdown(slug, cat, &text, note);
            } else {
                let cat = infer_category(&slug);
                self.pages
                    .push(HelpPage::from_markdown(slug, cat, &text, note));
            }
            loaded += 1;
        }
        Ok(loaded)
    }

    pub fn pages(&self) -> &[HelpPage] {
        &self.pages
    }

    pub fn by_slug(&self, slug: &str) -> Option<&HelpPage> {
        let norm = {
            let t = slug.trim();
            t.strip_suffix(".md").unwrap_or(t)
        };
        self.pages.iter().find(|p| p.slug == norm)
    }

    pub fn index_of(&self, slug: &str) -> Option<usize> {
        let norm = {
            let t = slug.trim();
            t.strip_suffix(".md").unwrap_or(t)
        };
        self.pages.iter().position(|p| p.slug == norm)
    }

    /// Resolves a CLI topic hint (slug, alias, or search keyword) to a page slug.
    pub fn resolve_topic(&self, hint: &str) -> Option<String> {
        let t = hint.trim();
        let low = t.strip_suffix(".md").unwrap_or(t).to_ascii_lowercase();
        if low.is_empty() {
            return None;
        }
        if let Some(p) = self.by_slug(&low) {
            return Some(p.slug.clone());
        }
        let alias = match low.as_str() {
            "shortcuts" | "keys" => Some("keyboard-shortcuts"),
            "files" | "disks" | "storage" => Some("files-and-disks"),
            "terminal" | "shell" | "sh" => Some("terminal-and-shell"),
            "ssh" | "sftp" | "scp" => Some("ssh-and-transfer"),
            "vnc" | "rfb" | "remoted" | "remote" => Some("remote-desktop"),
            "users" | "sudo" | "accounts" => Some("users-and-sudo"),
            "update" | "flash" => Some("updating"),
            "about" | "limits" | "wifi" | "bluetooth" | "sound" | "https" => {
                Some("about-and-limits")
            }
            _ => None,
        };
        if let Some(a) = alias {
            return Some(String::from(a));
        }
        self.search(&low).into_iter().next().map(|h| h.slug)
    }

    /// Case-insensitive multi-term ranked search across all help pages.
    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        if terms.is_empty() {
            return Vec::new();
        }

        let mut hits = Vec::new();
        for page in &self.pages {
            let mut score = 0u32;
            let mut matched_all = true;
            for term in &terms {
                let mut term_score = 0u32;
                if page.lower_title.contains(term.as_str()) {
                    term_score += 40;
                    if page.lower_title.starts_with(term.as_str()) {
                        term_score += 15;
                    }
                }
                if page.slug.contains(term.as_str()) {
                    term_score += 20;
                }
                for h in &page.lower_headings {
                    if h.contains(term.as_str()) {
                        term_score += 18;
                        break;
                    }
                }
                let body_hits = count_occurrences(&page.lower_plain, term.as_str()).min(12) as u32;
                term_score += body_hits * 4;

                if term_score == 0 {
                    matched_all = false;
                    break;
                }
                score += term_score;
            }
            if matched_all && score > 0 {
                let snippet = extract_snippet(&page.doc.plain_text, &page.lower_plain, &terms[0]);
                hits.push(SearchHit {
                    slug: page.slug.clone(),
                    title: page.doc.title.clone(),
                    category: page.category,
                    score,
                    snippet,
                });
            }
        }

        hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        hits
    }
}

fn count_occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.match_indices(needle).count()
}

fn extract_snippet(plain: &str, lower_plain: &str, term: &str) -> String {
    if let Some(pos) = lower_plain.find(term) {
        // Find the line containing `pos` for a clean, readable excerpt.
        let line_start = plain[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = plain[pos..]
            .find('\n')
            .map(|i| pos + i)
            .unwrap_or(plain.len());
        let line = plain[line_start..line_end].trim();
        return truncate_chars(line, 92);
    }
    let first = plain
        .lines()
        .nth(1)
        .or_else(|| plain.lines().next())
        .unwrap_or("");
    truncate_chars(first.trim(), 92)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn infer_category(slug: &str) -> HelpCategory {
    if slug.starts_with("cmd-") {
        HelpCategory::CommandReference
    } else if slug.contains("ssh") || slug.contains("net") || slug.contains("remote") {
        HelpCategory::NetworkAndRemote
    } else if slug.contains("trouble") || slug.contains("update") || slug.contains("user") {
        HelpCategory::Administration
    } else {
        HelpCategory::Reference
    }
}

fn title_from_slug(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                Some(first) => {
                    let mut s = String::new();
                    s.push(first.to_ascii_uppercase());
                    s.push_str(cs.as_str());
                    s
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
