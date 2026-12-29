//! Five-page Welcome Tour with real miniature vector drawings of the Ferrite OS desktop.
//!
//! 1. Application Launcher
//! 2. Windows & Snapping
//! 3. Files & Saving
//! 4. Connecting with SSH
//! 5. Remote Desktop & Themes

use fe_font::{Align, Ellipsis, Family, LayoutOptions, TextStyle, Weight, Wrap};
use fe_gfx::{Color, Point, RectF};
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::Ui;

pub const TOUR_PAGE_COUNT: usize = 5;

/// Copy and tips for one Welcome Tour page.
#[derive(Clone, Copy, Debug)]
pub struct TourPageMeta {
    pub index: usize,
    pub badge: &'static str,
    pub title: &'static str,
    pub lead: &'static str,
    pub bullets: &'static [&'static str],
    pub related_slug: &'static str,
    pub related_label: &'static str,
}

pub const TOUR_PAGES: [TourPageMeta; TOUR_PAGE_COUNT] = [
    TourPageMeta {
        index: 0,
        badge: "Step 1 of 5  |  Launcher",
        title: "Open anything from the Launcher",
        lead: "Tap the Super key alone or click Apps on the top panel to search every application and Settings page.",
        bullets: &[
            "Type a few letters such as 'term', 'files', or 'network' and press Enter.",
            "Switch open windows from the top panel or press Alt+Tab.",
            "Press Esc at any time to close the launcher.",
        ],
        related_slug: "desktop",
        related_label: "Read Desktop & Windows",
    },
    TourPageMeta {
        index: 1,
        badge: "Step 2 of 5  |  Windows",
        title: "Arrange windows with keyboard snapping",
        lead: "Tile two apps side by side without touching the mouse, or drag a titlebar to the left or right screen edge.",
        bullets: &[
            "Super+Left and Super+Right snap the focused window to half the screen.",
            "Super+Up maximizes; Super+Down restores or minimizes.",
            "Super+D shows the desktop and Super+L locks your session.",
        ],
        related_slug: "keyboard-shortcuts",
        related_label: "Read Keyboard Shortcuts",
    },
    TourPageMeta {
        index: 2,
        badge: "Step 3 of 5  |  Files",
        title: "Keep your files safe in /data",
        lead: "Your home folder, settings, and documents live on the writable /data partition, separate from system images.",
        bullets: &[
            "Use Files to browse Home, Documents, Downloads, Trash, and USB drives.",
            "Save documents in Text Editor or Paint with Ctrl+S.",
            "System updates replace /boot images without erasing your personal files.",
        ],
        related_slug: "files-and-disks",
        related_label: "Read Files & Disks",
    },
    TourPageMeta {
        index: 3,
        badge: "Step 4 of 5  |  SSH",
        title: "Connect and copy files over SSH",
        lead: "Built-in sshd listens on wired Ethernet port 22 with Ed25519 host keys and SFTP file transfer ready out of the box.",
        bullets: &[
            "Sign in remotely with: ssh yourname@ferrite.local",
            "Transfer files securely using sftp or scp over the same connection.",
            "Add your public SSH key in Settings -> Users for passwordless login.",
        ],
        related_slug: "ssh-and-transfer",
        related_label: "Read SSH & File Transfer",
    },
    TourPageMeta {
        index: 4,
        badge: "Step 5 of 5  |  Remote & Themes",
        title: "Remote desktop and visual themes",
        lead: "Control the graphical desktop over an SSH-tunneled VNC session and tailor the look with six built-in themes.",
        bullets: &[
            "remoted binds only to 127.0.0.1:5900 so traffic always travels over SSH.",
            "Connect with: vncviewer -via yourname@ferrite.local localhost:0",
            "Switch themes, accents, and display scaling (100%-200%) in Settings.",
        ],
        related_slug: "remote-desktop",
        related_label: "Read Remote Desktop",
    },
];

#[allow(clippy::too_many_arguments)]
fn draw_text(
    ui: &mut Ui<'_>,
    rect: RectF,
    text: &str,
    size: f32,
    weight: Weight,
    family: Family,
    color: Color,
    align: Align,
) {
    let style = TextStyle {
        family,
        weight,
        size,
        color: color.premultiplied(),
        ..ui.fonts().body
    };
    let opts = LayoutOptions {
        max_width: Some(rect.w.max(4.0)),
        wrap: Wrap::None,
        align,
        ellipsis: Ellipsis::End,
        max_lines: Some(1),
        ..LayoutOptions::default()
    };
    let y = rect.y + ((rect.h - size * 1.2) * 0.5).max(0.0);
    ui.painter()
        .text_layout(Point::new(rect.x, y), text, style, &opts);
}

fn draw_keycap(ui: &mut Ui<'_>, x: f32, y: f32, w: f32, h: f32, label: &str) {
    let colors = *ui.colors();
    let r = RectF::new(x, y, w, h);
    {
        let mut p = ui.painter();
        p.fill_round_rect(r, 5.0, colors.surface);
        p.stroke_round_rect(r, 5.0, 1.0, colors.line_strong);
    }
    draw_text(
        ui,
        r,
        label,
        10.5,
        Weight::MEDIUM,
        Family::Mono,
        colors.text,
        Align::Center,
    );
}

/// Draws the miniature Ferrite desktop shell frame (wallpaper + top panel) and returns
/// the inner desktop work area below the top panel.
fn draw_mini_desktop_frame(ui: &mut Ui<'_>, frame: RectF, clock_text: &str) -> RectF {
    let colors = *ui.colors();
    let panel_h = 22.0_f32;
    {
        let mut p = ui.painter();
        // Outer display bezel
        p.fill_round_rect(frame, 10.0, colors.desktop);
        p.stroke_round_rect(frame, 10.0, 1.5, colors.line_strong);
        // Subtle geometric wallpaper band
        let band = RectF::new(
            frame.x + 1.5,
            frame.y + panel_h,
            (frame.w - 3.0).max(0.0),
            ((frame.h - panel_h) * 0.42).max(0.0),
        );
        p.fill_rect(band, colors.surface2);
        // Top panel
        let panel = RectF::new(frame.x + 1.5, frame.y + 1.5, frame.w - 3.0, panel_h - 1.5);
        p.fill_rect(panel, colors.surface);
        p.line(
            Point::new(frame.x + 1.5, frame.y + panel_h),
            Point::new(frame.right() - 1.5, frame.y + panel_h),
            1.0,
            colors.line,
        );
        // Launcher pill on panel
        let apps_pill = RectF::new(frame.x + 8.0, frame.y + 4.5, 42.0, 13.0);
        p.fill_round_rect(apps_pill, 4.0, colors.accent_soft);
        // Status dots on right
        p.fill_circle(
            Point::new(frame.right() - 52.0, frame.y + 11.0),
            3.0,
            colors.ok,
        );
    }
    draw_text(
        ui,
        RectF::new(frame.x + 8.0, frame.y + 4.0, 42.0, 14.0),
        "Apps",
        9.5,
        Weight::MEDIUM,
        Family::Sans,
        colors.accent_text,
        Align::Center,
    );
    draw_text(
        ui,
        RectF::new(frame.right() - 46.0, frame.y + 4.0, 38.0, 14.0),
        clock_text,
        9.5,
        Weight::MEDIUM,
        Family::Mono,
        colors.text2,
        Align::Right,
    );
    RectF::new(
        frame.x + 8.0,
        frame.y + panel_h + 8.0,
        (frame.w - 16.0).max(40.0),
        (frame.h - panel_h - 16.0).max(40.0),
    )
}

fn draw_mini_window(
    ui: &mut Ui<'_>,
    rect: RectF,
    title: &str,
    focused: bool,
    dark_body: bool,
) -> RectF {
    let colors = *ui.colors();
    let title_h = 20.0_f32;
    let body_bg = if dark_body {
        Color::rgb(0x16, 0x1b, 0x22)
    } else {
        colors.surface
    };
    let border = if focused {
        colors.accent
    } else {
        colors.line_strong
    };
    {
        let mut p = ui.painter();
        p.fill_round_rect(rect, 7.0, body_bg);
        p.fill_rect(
            RectF::new(rect.x + 1.0, rect.y + 1.0, rect.w - 2.0, title_h - 1.0),
            colors.surface2,
        );
        p.line(
            Point::new(rect.x + 1.0, rect.y + title_h),
            Point::new(rect.right() - 1.0, rect.y + title_h),
            1.0,
            colors.line,
        );
        p.stroke_round_rect(rect, 7.0, if focused { 1.5 } else { 1.0 }, border);
        // Window control dots on right
        p.fill_circle(
            Point::new(rect.right() - 10.0, rect.y + 10.0),
            3.0,
            colors.danger,
        );
        p.fill_circle(
            Point::new(rect.right() - 20.0, rect.y + 10.0),
            3.0,
            colors.warn,
        );
        p.fill_circle(
            Point::new(rect.right() - 30.0, rect.y + 10.0),
            3.0,
            colors.line_strong,
        );
    }
    draw_text(
        ui,
        RectF::new(rect.x + 8.0, rect.y + 2.0, (rect.w - 46.0).max(20.0), 16.0),
        title,
        10.0,
        Weight::MEDIUM,
        Family::Sans,
        colors.text,
        Align::Left,
    );
    RectF::new(
        rect.x + 6.0,
        rect.y + title_h + 5.0,
        (rect.w - 12.0).max(12.0),
        (rect.h - title_h - 10.0).max(12.0),
    )
}

/// Renders the miniature illustration for the requested Welcome Tour page (`0..5`).
pub fn draw_tour_illustration(ui: &mut Ui<'_>, page_index: usize, area: RectF) {
    match page_index {
        0 => draw_page1_launcher(ui, area),
        1 => draw_page2_snapping(ui, area),
        2 => draw_page3_files(ui, area),
        3 => draw_page4_ssh(ui, area),
        _ => draw_page5_remote_and_themes(ui, area),
    }
}

/// Page 1: Miniature desktop with centered Launcher search overlay.
fn draw_page1_launcher(ui: &mut Ui<'_>, area: RectF) {
    let colors = *ui.colors();
    let frame = RectF::new(
        area.x,
        area.y,
        area.w,
        (area.h - 28.0).clamp(90.0, (area.h - 28.0).max(90.0)),
    );
    let work = draw_mini_desktop_frame(ui, frame, "12:40");

    // Subtle dimmed backdrop behind launcher
    let lw = (work.w * 0.56).clamp(190.0, 310.0);
    let lh = (work.h * 0.84).clamp(72.0, work.h.max(72.0));
    let lx = work.x + (work.w - lw) * 0.5;
    let ly = work.y + (work.h - lh) * 0.45;
    let lrect = RectF::new(lx, ly, lw, lh);

    {
        let mut p = ui.painter();
        p.fill_round_rect(lrect, 9.0, colors.surface);
        p.stroke_round_rect(lrect, 9.0, 1.5, colors.accent);
        // Search box
        let sbox = RectF::new(lx + 10.0, ly + 10.0, lw - 20.0, 24.0);
        p.fill_round_rect(sbox, 5.0, colors.surface2);
        p.stroke_round_rect(sbox, 5.0, 1.0, colors.accent);
    }
    draw_text(
        ui,
        RectF::new(lx + 18.0, ly + 12.0, lw - 36.0, 20.0),
        "term|",
        11.0,
        Weight::REGULAR,
        Family::Mono,
        colors.text,
        Align::Left,
    );

    let items = [
        ("Terminal", "Command shell (sh)", true),
        ("Files", "Browse folders & disks", false),
        ("Settings", "System preferences", false),
        ("System Monitor", "CPU, memory & processes", false),
    ];
    let mut ry = ly + 42.0;
    for (name, desc, selected) in items {
        if ry + 24.0 > lrect.bottom() - 6.0 {
            break;
        }
        let row = RectF::new(lx + 10.0, ry, lw - 20.0, 24.0);
        {
            let mut p = ui.painter();
            if selected {
                p.fill_round_rect(row, 5.0, colors.accent_soft);
            }
            let icon = RectF::new(row.x + 6.0, row.y + 5.0, 14.0, 14.0);
            p.fill_round_rect(
                icon,
                3.0,
                if selected {
                    colors.accent
                } else {
                    colors.surface3
                },
            );
        }
        draw_text(
            ui,
            RectF::new(row.x + 26.0, row.y + 3.0, 88.0, 18.0),
            name,
            10.5,
            Weight::MEDIUM,
            Family::Sans,
            if selected {
                colors.accent_text
            } else {
                colors.text
            },
            Align::Left,
        );
        draw_text(
            ui,
            RectF::new(row.x + 114.0, row.y + 3.0, (row.w - 120.0).max(20.0), 18.0),
            desc,
            9.5,
            Weight::REGULAR,
            Family::Sans,
            colors.text3,
            Align::Right,
        );
        ry += 28.0;
    }

    // Bottom keycap legend
    let ky = frame.bottom() + 8.0;
    let total_w = 248.0_f32;
    let kx = area.x + ((area.w - total_w) * 0.5).max(0.0);
    draw_keycap(ui, kx, ky, 56.0, 22.0, "Super");
    draw_text(
        ui,
        RectF::new(kx + 60.0, ky, 68.0, 22.0),
        "Toggle",
        10.5,
        Weight::REGULAR,
        Family::Sans,
        colors.text2,
        Align::Left,
    );
    draw_keycap(ui, kx + 128.0, ky, 56.0, 22.0, "Enter");
    draw_text(
        ui,
        RectF::new(kx + 188.0, ky, 64.0, 22.0),
        "Launch",
        10.5,
        Weight::REGULAR,
        Family::Sans,
        colors.text2,
        Align::Left,
    );
}

/// Page 2: Miniature desktop with two snapped windows side-by-side.
fn draw_page2_snapping(ui: &mut Ui<'_>, area: RectF) {
    let colors = *ui.colors();
    let frame = RectF::new(
        area.x,
        area.y,
        area.w,
        (area.h - 28.0).clamp(90.0, (area.h - 28.0).max(90.0)),
    );
    let work = draw_mini_desktop_frame(ui, frame, "12:42");

    let gap = 8.0_f32;
    let half_w = ((work.w - gap) * 0.5).max(60.0);
    let left_win = RectF::new(work.x, work.y, half_w, work.h);
    let right_win = RectF::new(work.x + half_w + gap, work.y, half_w, work.h);

    // Subtle accent snap outline around left half
    {
        let mut p = ui.painter();
        let halo = RectF::new(
            left_win.x - 2.0,
            left_win.y - 2.0,
            left_win.w + 4.0,
            left_win.h + 4.0,
        );
        p.fill_round_rect(halo, 9.0, colors.accent_soft);
    }

    let left_body = draw_mini_window(ui, left_win, "Text Editor - notes.txt", true, false);
    let code_lines = [
        "# Ferrite OS checklist",
        "1. Test ethernet link",
        "2. Check sshd status",
        "3. Save notes with Ctrl+S",
    ];
    for (idx, line) in code_lines.iter().enumerate() {
        let ly = left_body.y + idx as f32 * 16.0;
        if ly + 14.0 > left_body.bottom() {
            break;
        }
        draw_text(
            ui,
            RectF::new(left_body.x + 2.0, ly, left_body.w - 4.0, 14.0),
            line,
            9.5,
            if idx == 0 {
                Weight::MEDIUM
            } else {
                Weight::REGULAR
            },
            Family::Mono,
            if idx == 0 {
                colors.accent_text
            } else {
                colors.text2
            },
            Align::Left,
        );
    }

    let right_body = draw_mini_window(ui, right_win, "Terminal - sh", false, true);
    let term_lines = [
        ("alex@ferrite:~$ sysinfo", Color::rgb(0x7e, 0xe7, 0x87)),
        ("OS:     Ferrite 0.1.0", Color::rgb(0xd8, 0xe1, 0xe8)),
        ("Board:  Raspberry Pi 4", Color::rgb(0xd8, 0xe1, 0xe8)),
        ("Memory: 1.4 / 4.0 GiB", Color::rgb(0x8b, 0x94, 0x9e)),
        ("alex@ferrite:~$ _", Color::rgb(0x7e, 0xe7, 0x87)),
    ];
    for (idx, (line, col)) in term_lines.iter().enumerate() {
        let ly = right_body.y + idx as f32 * 15.0;
        if ly + 13.0 > right_body.bottom() {
            break;
        }
        draw_text(
            ui,
            RectF::new(right_body.x + 2.0, ly, right_body.w - 4.0, 14.0),
            line,
            9.0,
            Weight::REGULAR,
            Family::Mono,
            *col,
            Align::Left,
        );
    }

    let ky = frame.bottom() + 8.0;
    let total_w = 344.0_f32;
    let kx = area.x + ((area.w - total_w) * 0.5).max(0.0);
    draw_keycap(ui, kx, ky, 82.0, 22.0, "Super+Left");
    draw_keycap(ui, kx + 90.0, ky, 88.0, 22.0, "Super+Right");
    draw_keycap(ui, kx + 186.0, ky, 74.0, 22.0, "Super+Up");
    draw_keycap(ui, kx + 268.0, ky, 72.0, 22.0, "Alt+Tab");
}

/// Page 3: Miniature desktop showing Files window and Save dialog.
fn draw_page3_files(ui: &mut Ui<'_>, area: RectF) {
    let colors = *ui.colors();
    let frame = RectF::new(
        area.x,
        area.y,
        area.w,
        (area.h - 28.0).clamp(90.0, (area.h - 28.0).max(90.0)),
    );
    let work = draw_mini_desktop_frame(ui, frame, "12:45");

    let files_rect = RectF::new(
        work.x + 4.0,
        work.y + 2.0,
        (work.w * 0.80).max(160.0),
        (work.h * 0.86).clamp(64.0, work.h.max(64.0)),
    );
    let body = draw_mini_window(ui, files_rect, "Files - /home/alex/Documents", false, false);

    // Sidebar inside Files window
    let sb_w = (body.w * 0.28).clamp(64.0, 96.0);
    {
        let mut p = ui.painter();
        p.fill_round_rect(
            RectF::new(body.x, body.y, sb_w, body.h),
            4.0,
            colors.surface2,
        );
    }
    let places = [
        ("Home", false),
        ("Documents", true),
        ("Downloads", false),
        ("/data", false),
    ];
    for (idx, (lbl, active)) in places.iter().enumerate() {
        let py = body.y + 6.0 + idx as f32 * 20.0;
        if py + 16.0 > body.bottom() {
            break;
        }
        let pr = RectF::new(body.x + 4.0, py, sb_w - 8.0, 17.0);
        if *active {
            ui.painter().fill_round_rect(pr, 4.0, colors.accent_soft);
        }
        draw_text(
            ui,
            RectF::new(pr.x + 5.0, pr.y, pr.w - 8.0, pr.h),
            lbl,
            9.5,
            if *active {
                Weight::MEDIUM
            } else {
                Weight::REGULAR
            },
            Family::Sans,
            if *active {
                colors.accent_text
            } else {
                colors.text2
            },
            Align::Left,
        );
    }

    // File list on right side of Files window
    let list_x = body.x + sb_w + 8.0;
    let list_w = (body.right() - list_x - 4.0).max(40.0);
    let entries = [
        ("Projects/", "Folder", true),
        ("notes.txt", "2.4 KiB", false),
        ("setup.conf", "640 B", false),
        ("diagram.png", "48 KiB", false),
    ];
    for (idx, (name, sz, is_dir)) in entries.iter().enumerate() {
        let ey = body.y + 6.0 + idx as f32 * 21.0;
        if ey + 17.0 > body.bottom() {
            break;
        }
        {
            let mut p = ui.painter();
            let ico = RectF::new(list_x, ey + 3.0, 11.0, 11.0);
            p.fill_round_rect(ico, 2.5, if *is_dir { colors.warn } else { colors.info });
        }
        draw_text(
            ui,
            RectF::new(list_x + 16.0, ey, (list_w - 64.0).max(20.0), 17.0),
            name,
            9.5,
            Weight::REGULAR,
            Family::Sans,
            colors.text,
            Align::Left,
        );
        draw_text(
            ui,
            RectF::new(list_x + list_w - 50.0, ey, 48.0, 17.0),
            sz,
            9.0,
            Weight::REGULAR,
            Family::Mono,
            colors.text3,
            Align::Right,
        );
    }

    // Floating Save mini-dialog on bottom-right
    let dlg_w = (work.w * 0.44).clamp(158.0, 224.0);
    let dlg_h = 84.0_f32;
    let dlg_rect = RectF::new(
        work.right() - dlg_w - 4.0,
        work.bottom() - dlg_h - 2.0,
        dlg_w,
        dlg_h,
    );
    let dbody = draw_mini_window(ui, dlg_rect, "Save Document", true, false);
    {
        let mut p = ui.painter();
        let field = RectF::new(dbody.x + 2.0, dbody.y + 2.0, dbody.w - 4.0, 20.0);
        p.fill_round_rect(field, 4.0, colors.surface2);
        p.stroke_round_rect(field, 4.0, 1.0, colors.accent);
        let save_btn = RectF::new(dbody.right() - 56.0, dbody.bottom() - 21.0, 54.0, 20.0);
        p.fill_round_rect(save_btn, 4.0, colors.accent);
    }
    draw_text(
        ui,
        RectF::new(dbody.x + 8.0, dbody.y + 3.0, dbody.w - 14.0, 18.0),
        "notes.txt",
        9.5,
        Weight::REGULAR,
        Family::Mono,
        colors.text,
        Align::Left,
    );
    draw_text(
        ui,
        RectF::new(dbody.right() - 56.0, dbody.bottom() - 21.0, 54.0, 20.0),
        "Save",
        9.5,
        Weight::MEDIUM,
        Family::Sans,
        colors.on_accent,
        Align::Center,
    );

    let ky = frame.bottom() + 8.0;
    draw_text(
        ui,
        RectF::new(area.x, ky, area.w, 22.0),
        "Personal files stay on /data (ext2)  |  System images live on /boot (FAT32)",
        10.5,
        Weight::REGULAR,
        Family::Sans,
        colors.text2,
        Align::Center,
    );
}

/// Page 4: Miniature SSH & SFTP connection diagram from laptop to Raspberry Pi 4.
fn draw_page4_ssh(ui: &mut Ui<'_>, area: RectF) {
    let colors = *ui.colors();
    let frame = RectF::new(
        area.x,
        area.y,
        area.w,
        (area.h - 28.0).clamp(90.0, (area.h - 28.0).max(90.0)),
    );
    {
        let mut p = ui.painter();
        p.fill_round_rect(frame, 10.0, colors.desktop);
        p.stroke_round_rect(frame, 10.0, 1.5, colors.line_strong);
    }
    let pad = 16.0_f32;
    let inner = RectF::new(
        frame.x + pad,
        frame.y + pad,
        (frame.w - pad * 2.0).max(120.0),
        (frame.h - pad * 2.0).max(40.0),
    );

    let bridge_w = (inner.w * 0.24).clamp(84.0, 130.0);
    let card_w = ((inner.w - bridge_w - 16.0) * 0.5).max(100.0);
    let left_card = RectF::new(inner.x, inner.y + 8.0, card_w, inner.h - 16.0);
    let right_card = RectF::new(
        inner.right() - card_w,
        inner.y + 8.0,
        card_w,
        inner.h - 16.0,
    );

    // Left: Your Computer terminal
    let lbody = draw_mini_window(ui, left_card, "Your Computer", true, true);
    let cmds = [
        ("$ ssh alex@ferrite.local", Color::rgb(0x7e, 0xe7, 0x87)),
        ("Connected (Ed25519)", Color::rgb(0x8b, 0x94, 0x9e)),
        ("alex@ferrite:~$ uname -a", Color::rgb(0xd8, 0xe1, 0xe8)),
        ("Ferrite 0.1.0 aarch64", Color::rgb(0x79, 0xc0, 0xff)),
        ("$ sftp alex@ferrite.local", Color::rgb(0x7e, 0xe7, 0x87)),
        ("sftp> put report.txt", Color::rgb(0xd8, 0xe1, 0xe8)),
    ];
    for (idx, (line, col)) in cmds.iter().enumerate() {
        let ly = lbody.y + 2.0 + idx as f32 * 16.0;
        if ly + 14.0 > lbody.bottom() {
            break;
        }
        draw_text(
            ui,
            RectF::new(lbody.x + 2.0, ly, lbody.w - 4.0, 14.0),
            line,
            9.0,
            Weight::REGULAR,
            Family::Mono,
            *col,
            Align::Left,
        );
    }

    // Center: Encrypted SSH bridge
    let mid_y = left_card.y + left_card.h * 0.5;
    let bx1 = left_card.right() + 6.0;
    let bx2 = right_card.x - 6.0;
    let pill_w = (bx2 - bx1 - 4.0).max(56.0);
    let pill = RectF::new(bx1 + 2.0, mid_y - 24.0, pill_w, 20.0);
    {
        let mut p = ui.painter();
        p.line(
            Point::new(bx1, mid_y + 4.0),
            Point::new(bx2, mid_y + 4.0),
            2.0,
            colors.accent,
        );
        // Arrowhead pointing right
        p.line(
            Point::new(bx2 - 6.0, mid_y - 1.0),
            Point::new(bx2, mid_y + 4.0),
            2.0,
            colors.accent,
        );
        p.line(
            Point::new(bx2 - 6.0, mid_y + 9.0),
            Point::new(bx2, mid_y + 4.0),
            2.0,
            colors.accent,
        );
        p.fill_round_rect(pill, 10.0, colors.accent_soft);
    }
    draw_text(
        ui,
        pill,
        "TCP :22",
        9.5,
        Weight::MEDIUM,
        Family::Mono,
        colors.accent_text,
        Align::Center,
    );
    draw_text(
        ui,
        RectF::new(bx1, mid_y + 10.0, bx2 - bx1, 16.0),
        "SSH-2 / SFTP",
        9.0,
        Weight::REGULAR,
        Family::Sans,
        colors.text3,
        Align::Center,
    );

    // Right: Raspberry Pi 4 board card
    {
        let mut p = ui.painter();
        p.fill_round_rect(right_card, 8.0, colors.surface);
        p.stroke_round_rect(right_card, 8.0, 1.5, colors.ok);
        // Board header strip
        p.fill_rect(
            RectF::new(
                right_card.x + 1.0,
                right_card.y + 1.0,
                right_card.w - 2.0,
                22.0,
            ),
            colors.surface2,
        );
        p.fill_circle(
            Point::new(right_card.x + 14.0, right_card.y + 12.0),
            4.0,
            colors.ok,
        );
        // Miniature SoC square + Ethernet port graphic
        let soc = RectF::new(right_card.x + 16.0, right_card.y + 38.0, 38.0, 38.0);
        p.fill_round_rect(soc, 4.0, colors.surface3);
        p.stroke_round_rect(soc, 4.0, 1.0, colors.line_strong);
        let eth = RectF::new(right_card.right() - 42.0, right_card.y + 40.0, 28.0, 24.0);
        p.fill_round_rect(eth, 3.0, colors.surface2);
        p.stroke_round_rect(eth, 3.0, 1.0, colors.accent);
    }
    draw_text(
        ui,
        RectF::new(
            right_card.x + 24.0,
            right_card.y + 3.0,
            right_card.w - 30.0,
            18.0,
        ),
        "Ferrite OS (Pi 4)",
        10.0,
        Weight::MEDIUM,
        Family::Sans,
        colors.text,
        Align::Left,
    );
    draw_text(
        ui,
        RectF::new(right_card.x + 16.0, right_card.y + 50.0, 38.0, 14.0),
        "BCM",
        8.5,
        Weight::BOLD,
        Family::Mono,
        colors.text2,
        Align::Center,
    );
    draw_text(
        ui,
        RectF::new(right_card.right() - 42.0, right_card.y + 45.0, 28.0, 14.0),
        "ETH",
        8.5,
        Weight::MEDIUM,
        Family::Mono,
        colors.accent_text,
        Align::Center,
    );
    let status_rows = [
        ("sshd", "Active on :22"),
        ("mDNS", "ferrite.local"),
        ("Auth", "Keys & Argon2id"),
    ];
    for (idx, (k, v)) in status_rows.iter().enumerate() {
        let sy = right_card.y + 88.0 + idx as f32 * 18.0;
        if sy + 15.0 > right_card.bottom() - 4.0 {
            break;
        }
        draw_text(
            ui,
            RectF::new(right_card.x + 12.0, sy, 46.0, 15.0),
            k,
            9.5,
            Weight::MEDIUM,
            Family::Sans,
            colors.text3,
            Align::Left,
        );
        draw_text(
            ui,
            RectF::new(
                right_card.x + 56.0,
                sy,
                (right_card.w - 68.0).max(30.0),
                15.0,
            ),
            v,
            9.5,
            Weight::REGULAR,
            Family::Mono,
            colors.text,
            Align::Right,
        );
    }

    let ky = frame.bottom() + 8.0;
    draw_text(
        ui,
        RectF::new(area.x, ky, area.w, 22.0),
        "No root password login over SSH  |  Use your admin account + sudo",
        10.5,
        Weight::REGULAR,
        Family::Sans,
        colors.text2,
        Align::Center,
    );
}

/// Page 5: Miniature Remote Desktop (VNC over SSH) + 6 built-in Themes & Accents showcase.
fn draw_page5_remote_and_themes(ui: &mut Ui<'_>, area: RectF) {
    let colors = *ui.colors();
    let frame = RectF::new(
        area.x,
        area.y,
        area.w,
        (area.h - 28.0).clamp(90.0, (area.h - 28.0).max(90.0)),
    );
    {
        let mut p = ui.painter();
        p.fill_round_rect(frame, 10.0, colors.desktop);
        p.stroke_round_rect(frame, 10.0, 1.5, colors.line_strong);
    }
    let pad = 12.0_f32;
    let inner = RectF::new(
        frame.x + pad,
        frame.y + pad,
        (frame.w - pad * 2.0).max(120.0),
        (frame.h - pad * 2.0).max(40.0),
    );
    let gap = 12.0_f32;
    let left_w = ((inner.w - gap) * 0.48).max(120.0);
    let right_w = (inner.w - gap - left_w).max(120.0);

    // Left: VNC Viewer framing a live miniature Ferrite desktop
    let vnc_win = RectF::new(inner.x, inner.y, left_w, inner.h);
    let vbody = draw_mini_window(ui, vnc_win, "VNC Viewer - 127.0.0.1:5900", true, false);
    let nested = RectF::new(vbody.x, vbody.y, vbody.w, (vbody.h - 22.0).max(60.0));
    let nwork = draw_mini_desktop_frame(ui, nested, "12:48");
    let mini_app = RectF::new(nwork.x + 8.0, nwork.y + 4.0, nwork.w - 16.0, nwork.h - 8.0);
    let _ = draw_mini_window(ui, mini_app, "Settings", false, false);
    draw_text(
        ui,
        RectF::new(vbody.x, vbody.bottom() - 18.0, vbody.w, 16.0),
        "Tunneled over SSH  |  Loopback only",
        9.0,
        Weight::MEDIUM,
        Family::Mono,
        colors.accent_text,
        Align::Center,
    );

    // Right: 6 real theme swatches + 6 accent dots
    let right_x = inner.x + left_w + gap;
    draw_text(
        ui,
        RectF::new(right_x, inner.y, right_w, 16.0),
        "Six Built-in Themes & Accents",
        10.5,
        Weight::MEDIUM,
        Family::Sans,
        colors.text,
        Align::Left,
    );

    let theme_cards: [(ThemeId, &str); 6] = [
        (ThemeId::CoreLight, "Core Light"),
        (ThemeId::CoreDark, "Core Dark"),
        (ThemeId::Basalt, "Basalt"),
        (ThemeId::Paper, "Paper"),
        (ThemeId::Moss, "Moss"),
        (ThemeId::HighContrast, "High Contrast"),
    ];
    let cols = 2usize;
    let cgap = 8.0_f32;
    let cw = ((right_w - cgap) / cols as f32).max(60.0);
    let ch = ((inner.h - 52.0 - cgap * 2.0) / 3.0).clamp(32.0, 48.0);

    for (idx, (tid, name)) in theme_cards.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let cx = right_x + col as f32 * (cw + cgap);
        let cy = inner.y + 22.0 + row as f32 * (ch + cgap);
        let cr = RectF::new(cx, cy, cw, ch);
        let tc = Theme::new(*tid, Accent::Enamel, 13).colors;
        {
            let mut p = ui.painter();
            p.fill_round_rect(cr, 6.0, tc.surface);
            p.stroke_round_rect(cr, 6.0, 1.0, tc.line_strong);
            // Mini accent bar inside theme preview card
            p.fill_round_rect(
                RectF::new(cr.x + 6.0, cr.y + 6.0, 22.0, 6.0),
                3.0,
                tc.accent,
            );
            p.fill_round_rect(
                RectF::new(cr.x + 32.0, cr.y + 6.0, (cr.w - 40.0).max(8.0), 6.0),
                3.0,
                tc.surface2,
            );
        }
        draw_text(
            ui,
            RectF::new(cr.x + 6.0, cr.bottom() - 18.0, cr.w - 12.0, 14.0),
            name,
            9.5,
            Weight::MEDIUM,
            Family::Sans,
            tc.text,
            Align::Left,
        );
    }

    // 6 Accent dots along bottom of right pane
    let accents = [
        Accent::Enamel,
        Accent::Copper,
        Accent::Cobalt,
        Accent::Plum,
        Accent::Amber,
        Accent::Steel,
    ];
    let ay = inner.bottom() - 12.0;
    draw_text(
        ui,
        RectF::new(right_x, ay - 7.0, 56.0, 16.0),
        "Accents:",
        9.5,
        Weight::REGULAR,
        Family::Sans,
        colors.text3,
        Align::Left,
    );
    for (idx, acc) in accents.iter().enumerate() {
        let ac = Theme::new(ThemeId::CoreLight, *acc, 13).colors.accent;
        let ax = right_x + 62.0 + idx as f32 * 22.0;
        if ax + 8.0 <= right_x + right_w {
            let mut p = ui.painter();
            p.fill_circle(Point::new(ax, ay + 1.0), 6.0, ac);
            p.stroke_round_rect(
                RectF::new(ax - 6.0, ay - 5.0, 12.0, 12.0),
                6.0,
                1.0,
                colors.line,
            );
        }
    }

    let ky = frame.bottom() + 8.0;
    draw_text(
        ui,
        RectF::new(area.x, ky, area.w, 22.0),
        "Open Settings -> Appearance or Remote Access anytime from the Launcher",
        10.5,
        Weight::REGULAR,
        Family::Sans,
        colors.text2,
        Align::Center,
    );
}
