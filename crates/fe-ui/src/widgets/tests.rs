//! Unit tests for `fe-ui` widgets and text editing.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use core::time::Duration;

use fe_abi::input::{
    KEY_5, KEY_BACKSPACE, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_KP4,
    KEY_KPENTER, KEY_LEFT, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT, KEY_SPACE, KEY_TAB, KEY_UP, KEY_Z,
};
use fe_display::{Modifiers, PointerShape};
use fe_gfx::{Color, Point, RectF};
use fe_image::Image;
use fe_theme::{Accent, Theme, ThemeId};
use fe_ulib::fs;

use crate::app::{App, WindowCommand};
use crate::context::Ui;
use crate::event::{KeyAction, KeyEvent, PointerButton, UiEvent};
use crate::geom::{Edges, Size};
use crate::id::Id;
use crate::layout::StackLayout;
use crate::testing::{TestApp, TestConfig};
use crate::text::EditBuffer;
use crate::widgets::{
    BadgeTone, ButtonStyle, ChartSeries, FileChooserMode, FileChooserResult, LabelStyle, MenuItem,
    MessageBoxButtons, MessageBoxResult, SortOrder, TableColumn, TextFieldOptions, ToastKind,
};

const ZERO_RECT: RectF = RectF {
    x: 0.0,
    y: 0.0,
    w: 0.0,
    h: 0.0,
};

const CTRL: Modifiers = Modifiers {
    ctrl: true,
    ..Modifiers::NONE
};

const SHIFT: Modifiers = Modifiers {
    shift: true,
    ..Modifiers::NONE
};

const CTRL_SHIFT: Modifiers = Modifiers {
    ctrl: true,
    shift: true,
    ..Modifiers::NONE
};

fn cfg(w: f32, h: f32) -> TestConfig {
    TestConfig::new(w, h)
}

fn col(gap: f32, pad: f32) -> StackLayout {
    StackLayout::column(gap).padding(Edges::all(pad))
}

fn row(gap: f32) -> StackLayout {
    StackLayout::row(gap)
}

fn click_rect_center<A: App>(app: &mut TestApp<A>, rect: RectF) {
    app.click_at(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
}

#[test]
fn labels_styles_wrapping_ellipsis_rich_and_selectable() {
    struct LabelApp {
        wrapped_rect: RectF,
        ellipsis_rect: RectF,
        rich_rect: RectF,
        sel_rect: RectF,
    }
    impl App for LabelApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(6.0, 12.0), |ui| {
                ui.heading("Heading");
                ui.section_title("Section");
                ui.label("Body text");
                ui.caption("Caption");
                ui.label_styled("Mono", LabelStyle::Mono);
                ui.label_styled("Accent", LabelStyle::Accent);
                ui.label_styled("Ok", LabelStyle::Ok);
                ui.label_styled("Warn", LabelStyle::Warn);
                ui.label_styled("Danger", LabelStyle::Danger);
                ui.label_styled("Secondary", LabelStyle::Secondary);
                ui.label_styled("Strong", LabelStyle::Strong);
                let w = ui.label_wrapped(
                    "A long paragraph that must wrap cleanly across multiple lines inside a narrow container.",
                    LabelStyle::Body,
                );
                self.wrapped_rect = w.rect;
                let e = ui.label_ellipsis(
                    "An overly long single-line label that should truncate with an ellipsis",
                    LabelStyle::Body,
                    120.0,
                );
                self.ellipsis_rect = e.rect;
                let r = ui.label_rich(&[
                    ("Status: ", LabelStyle::Secondary),
                    ("OK ", LabelStyle::Accent),
                    ("42ms", LabelStyle::Mono),
                ]);
                self.rich_rect = r.rect;
                let s = ui.label_selectable("Copyable token 0xDEAD", LabelStyle::Mono);
                self.sel_rect = s.rect;
            });
        }
    }

    let mut test = TestApp::new(
        LabelApp {
            wrapped_rect: ZERO_RECT,
            ellipsis_rect: ZERO_RECT,
            rich_rect: ZERO_RECT,
            sel_rect: ZERO_RECT,
        },
        cfg(260.0, 520.0),
    )
    .expect("create LabelApp");

    assert!(
        test.app().wrapped_rect.h > 30.0,
        "wrapped label should span multiple lines: {}",
        test.app().wrapped_rect.h
    );
    assert!(test.app().ellipsis_rect.w <= 121.0);
    assert!(test.app().rich_rect.w > 40.0);
    assert!(test.app().rich_rect.h > 10.0);

    // Focus selectable label, Ctrl+A to select all, and Ctrl+C to copy.
    let sel_rect = test.app().sel_rect;
    click_rect_center(&mut test, sel_rect);
    test.press_shortcut("Ctrl+A").expect("Ctrl+A");
    test.press_shortcut("Ctrl+C").expect("Ctrl+C");
    assert!(
        test.last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::SetClipboard(t) if t == "Copyable token 0xDEAD")),
        "selectable label should emit clipboard command on Ctrl+C"
    );
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn buttons_variants_icon_tooltip_menu_focus_and_disabled() {
    struct BtnApp {
        clicks: [usize; 5],
        icon_clicks: usize,
        menu_choice: Option<usize>,
        disabled_clicks: usize,
        icon_rect: RectF,
        disabled_rect: RectF,
    }
    impl App for BtnApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                if ui.button("Normal").clicked {
                    self.clicks[0] += 1;
                }
                if ui.primary_button("Primary").clicked {
                    self.clicks[1] += 1;
                }
                if ui.danger_button("Danger").clicked {
                    self.clicks[2] += 1;
                }
                if ui.flat_button("Flat").clicked {
                    self.clicks[3] += 1;
                }
                if ui.button_styled("Styled", ButtonStyle::Primary).clicked {
                    self.clicks[4] += 1;
                }
                let ir = ui.icon_button("settings", "Open Settings");
                self.icon_rect = ir.rect;
                if ir.clicked {
                    self.icon_clicks += 1;
                }
                let items = [
                    MenuItem::new("Export PNG"),
                    MenuItem::new("Export SVG"),
                    MenuItem::new("Disabled Action").enabled(false),
                ];
                if let Some(choice) = ui.button_with_menu("Actions", &items) {
                    self.menu_choice = Some(choice);
                }
                ui.with_disabled(true, |ui| {
                    let r = ui.button("Locked");
                    self.disabled_rect = r.rect;
                    if r.clicked {
                        self.disabled_clicks += 1;
                    }
                });
            });
        }
    }

    let mut test = TestApp::new(
        BtnApp {
            clicks: [0; 5],
            icon_clicks: 0,
            menu_choice: None,
            disabled_clicks: 0,
            icon_rect: ZERO_RECT,
            disabled_rect: ZERO_RECT,
        },
        cfg(420.0, 480.0),
    )
    .expect("create BtnApp");

    test.click_label("Normal").expect("click Normal");
    test.click_label("Primary").expect("click Primary");
    test.click_label("Danger").expect("click Danger");
    test.click_label("Flat").expect("click Flat");
    test.click_label("Styled").expect("click Styled");
    assert_eq!(test.app().clicks, [1, 1, 1, 1, 1]);

    // Hover icon button to show tooltip overlay, then click.
    let icon_rect = test.app().icon_rect;
    test.move_to(
        icon_rect.x + icon_rect.w * 0.5,
        icon_rect.y + icon_rect.h * 0.5,
    );
    assert!(
        test.overlays().iter().any(|o| o.is_popup()),
        "hovering icon_button should emit tooltip popup"
    );
    click_rect_center(&mut test, icon_rect);
    assert_eq!(test.app().icon_clicks, 1);

    // Disabled button ignores clicks.
    let dis_rect = test.app().disabled_rect;
    click_rect_center(&mut test, dis_rect);
    assert_eq!(test.app().disabled_clicks, 0);

    // Button with menu opens popup overlay and selects an item.
    test.click_label("Actions").expect("open menu button");
    assert!(
        test.overlays().iter().any(|o| o.is_popup()),
        "button_with_menu should emit popup overlay"
    );
    let item_rect = test
        .widget_rect("Export SVG")
        .expect("Export SVG recorded in popup");
    click_rect_center(&mut test, item_rect);
    assert_eq!(test.app().menu_choice, Some(1));
    test.step();
    assert!(
        test.overlays().is_empty(),
        "menu popup should close after selection"
    );

    // Keyboard focus via Tab and activation via Enter.
    test.press_key(KEY_TAB, Modifiers::NONE);
    assert!(test.focused_id().is_some());
    test.press_key(KEY_ENTER, Modifiers::NONE);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn checkbox_toggle_motion_radio_and_segmented_control() {
    struct ControlsApp {
        checked: bool,
        toggled: bool,
        radio_idx: usize,
        seg_idx: usize,
        disabled_checked: bool,
        seg_rect: RectF,
    }
    impl App for ControlsApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(10.0, 16.0), |ui| {
                ui.checkbox("Enable Wi-Fi", &mut self.checked);
                ui.toggle("Dark Mode", &mut self.toggled);
                if ui.radio("Low", self.radio_idx == 0).clicked {
                    self.radio_idx = 0;
                }
                if ui.radio("High", self.radio_idx == 1).clicked {
                    self.radio_idx = 1;
                }
                let sr = ui.segmented_control(&["Day", "Week", "Month"], &mut self.seg_idx);
                self.seg_rect = sr.rect;
                ui.with_disabled(true, |ui| {
                    ui.checkbox("Disabled Check", &mut self.disabled_checked);
                });
            });
        }
    }

    let mut test = TestApp::new(
        ControlsApp {
            checked: false,
            toggled: false,
            radio_idx: 0,
            seg_idx: 0,
            disabled_checked: false,
            seg_rect: ZERO_RECT,
        },
        cfg(420.0, 360.0),
    )
    .expect("create ControlsApp");

    test.click_label("Enable Wi-Fi").expect("click checkbox");
    assert!(test.app().checked);
    test.press_key(KEY_SPACE, Modifiers::NONE);
    assert!(!test.app().checked, "Space should toggle focused checkbox");

    // Toggle animates with repaint_after when reduce_motion is false.
    test.click_label("Dark Mode").expect("click toggle");
    assert!(test.app().toggled);
    assert!(
        test.repaint_after().is_some(),
        "toggle should request animation repaint"
    );
    test.advance_time(Duration::from_millis(60));
    test.advance_time(Duration::from_millis(200));
    assert!(
        test.repaint_after().is_none(),
        "toggle animation should settle"
    );

    // Radio selection.
    test.click_label("High").expect("click radio High");
    assert_eq!(test.app().radio_idx, 1);

    // Segmented control click & keyboard arrows.
    let sr = test.app().seg_rect;
    test.click_at(sr.x + sr.w * 0.5, sr.y + sr.h * 0.5);
    assert_eq!(test.app().seg_idx, 1);
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    assert_eq!(test.app().seg_idx, 2);
    test.press_key(KEY_HOME, Modifiers::NONE);
    assert_eq!(test.app().seg_idx, 0);
    test.press_key(KEY_END, Modifiers::NONE);
    assert_eq!(test.app().seg_idx, 2);

    // Disabled checkbox does not toggle.
    test.click_label("Disabled Check").expect("click disabled");
    assert!(!test.app().disabled_checked);

    test.assert_damage_matches_full().expect("damage matches");

    // With reduce_motion = true, toggle snaps immediately without repaint timer.
    let mut rm = TestApp::new(
        ControlsApp {
            checked: false,
            toggled: false,
            radio_idx: 0,
            seg_idx: 0,
            disabled_checked: false,
            seg_rect: ZERO_RECT,
        },
        cfg(420.0, 360.0).reduce_motion(true),
    )
    .expect("create reduce_motion ControlsApp");
    rm.click_label("Dark Mode").expect("click toggle");
    assert!(rm.app().toggled);
    assert_ne!(
        rm.repaint_after(),
        Some(Duration::from_millis(16)),
        "reduce_motion toggle must not schedule 16ms animation ticks"
    );
    rm.step();
    assert!(
        rm.repaint_after().is_none(),
        "reduce_motion toggle should settle immediately on the next frame"
    );
}

#[test]
fn slider_drag_keyboard_bounds_and_disabled() {
    struct SliderApp {
        val: f32,
        degen: f32,
        locked: f32,
        rect: RectF,
        locked_rect: RectF,
    }
    impl App for SliderApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(12.0, 16.0), |ui| {
                self.rect = ui.slider("Volume", &mut self.val, 0.0, 100.0).rect;
                ui.slider("Flat", &mut self.degen, 5.0, 5.0);
                ui.with_disabled(true, |ui| {
                    self.locked_rect = ui.slider("Locked", &mut self.locked, 0.0, 100.0).rect;
                });
            });
        }
    }

    let mut test = TestApp::new(
        SliderApp {
            val: 50.0,
            degen: 5.0,
            locked: 25.0,
            rect: ZERO_RECT,
            locked_rect: ZERO_RECT,
        },
        cfg(400.0, 260.0),
    )
    .expect("create SliderApp");

    let r = test.app().rect;
    let track_y = r.y + r.h - 10.0;
    test.drag(
        Point::new(r.x + r.w * 0.5, track_y),
        Point::new(r.x + r.w - 4.0, track_y),
    );
    assert!(
        test.app().val > 90.0,
        "dragging right should raise slider value: {}",
        test.app().val
    );

    test.press_key(KEY_HOME, Modifiers::NONE);
    assert!((test.app().val - 0.0).abs() < 0.01);
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    assert!(test.app().val > 0.0);
    test.press_key(KEY_END, Modifiers::NONE);
    assert!((test.app().val - 100.0).abs() < 0.01);
    test.press_key(KEY_PAGEDOWN, Modifiers::NONE);
    assert!(test.app().val < 100.0);

    let lr = test.app().locked_rect;
    test.drag(
        Point::new(lr.x + 10.0, lr.y + lr.h - 10.0),
        Point::new(lr.x + lr.w - 10.0, lr.y + lr.h - 10.0),
    );
    assert!((test.app().locked - 25.0).abs() < 0.01);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn number_field_typing_steppers_clamping_and_escape() {
    struct NumApp {
        value: f64,
        rect: RectF,
    }
    impl App for NumApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                self.rect = ui.number_field("Port", &mut self.value, 1.0, 100.0).rect;
            });
        }
    }

    let mut test = TestApp::new(
        NumApp {
            value: 10.0,
            rect: ZERO_RECT,
        },
        cfg(360.0, 160.0),
    )
    .expect("create NumApp");

    let r = test.app().rect;
    // Click the increase (+) and decrease (-) steppers.
    test.click_label("Port increase").expect("click +");
    assert!((test.app().value - 11.0).abs() < 1e-6);
    test.click_label("Port decrease").expect("click -");
    assert!((test.app().value - 10.0).abs() < 1e-6);

    // Focus the text area, select all, type out-of-range 250, press Enter -> clamps to 100.
    test.click_at(r.x + 20.0, r.y + r.h * 0.5);
    test.press_shortcut("Ctrl+A").expect("Ctrl+A");
    test.type_text("250");
    test.press_key(KEY_ENTER, Modifiers::NONE);
    assert!((test.app().value - 100.0).abs() < 1e-6);

    // Down key steps value down.
    test.press_key(KEY_DOWN, Modifiers::NONE);
    assert!((test.app().value - 99.0).abs() < 1e-6);

    // Typing invalid text and hitting Escape reverts to committed value.
    test.press_shortcut("Ctrl+A").expect("Ctrl+A");
    test.type_text("-");
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert!((test.app().value - 99.0).abs() < 1e-6);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn progress_spinner_tabs_breadcrumbs_collapsible_badges_and_toast() {
    struct MiscApp {
        tab: usize,
        crumb_clicked: Option<usize>,
        expanded: bool,
        toast_dismissed: bool,
        inner_btn_clicks: usize,
    }
    impl App for MiscApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 12.0), |ui| {
                ui.progress_bar(0.45);
                ui.progress_bar(f32::NAN);
                ui.progress_bar(1.5);
                ui.row_with(row(8.0), |ui| {
                    ui.spinner();
                    ui.separator();
                    ui.badge("Neutral", BadgeTone::Neutral);
                    ui.badge("Accent", BadgeTone::Accent);
                    ui.badge("Copper", BadgeTone::Copper);
                    ui.badge("Ok", BadgeTone::Ok);
                    ui.badge("Warn", BadgeTone::Warn);
                    ui.badge("Danger", BadgeTone::Danger);
                    ui.badge("Info", BadgeTone::Info);
                });
                ui.separator();
                ui.tabs(&["General", "Network", "About"], &mut self.tab);
                if let Some(idx) = ui.breadcrumbs(&["Root", "Home", "Docs"]) {
                    self.crumb_clicked = Some(idx);
                }
                ui.card(|ui| {
                    ui.collapsible("Advanced", &mut self.expanded, |ui| {
                        if ui.button("Inner Action").clicked {
                            self.inner_btn_clicks += 1;
                        }
                    });
                });
                if !self.toast_dismissed && ui.toast("Saved changes", ToastKind::Ok).clicked {
                    self.toast_dismissed = true;
                }
                ui.toast("Info note", ToastKind::Info);
                ui.toast("Warning note", ToastKind::Warn);
                ui.toast("Error note", ToastKind::Danger);
                ui.empty_state("folder", "No items", "Add a file to begin");
                ui.status_bar("Ready", "Ln 1, Col 1");
            });
        }
    }

    let mut test = TestApp::new(
        MiscApp {
            tab: 0,
            crumb_clicked: None,
            expanded: false,
            toast_dismissed: false,
            inner_btn_clicks: 0,
        },
        cfg(640.0, 680.0),
    )
    .expect("create MiscApp");

    // Spinner requests repaint when reduce_motion is false.
    assert!(test.repaint_after().is_some());

    // Tabs switching via click and arrow keys.
    test.click_label("Network").expect("click Network tab");
    assert_eq!(test.app().tab, 1);
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    assert_eq!(test.app().tab, 2);
    test.press_key(KEY_HOME, Modifiers::NONE);
    assert_eq!(test.app().tab, 0);

    // Breadcrumbs: clicking ancestor returns index; clicking leaf does not.
    test.click_label("Docs").expect("click leaf crumb");
    assert_eq!(test.app().crumb_clicked, None);
    test.click_label("Home").expect("click Home crumb");
    assert_eq!(test.app().crumb_clicked, Some(1));

    // Collapsible starts collapsed so Inner Action is absent.
    assert!(test.find_by_label("Inner Action").is_none());
    test.click_label("Advanced").expect("expand collapsible");
    assert!(test.app().expanded);
    assert!(test.find_by_label("Inner Action").is_some());
    test.click_label("Inner Action").expect("click inner");
    assert_eq!(test.app().inner_btn_clicks, 1);

    // Toast dismiss click.
    test.click_label("Saved changes").expect("dismiss toast");
    assert!(test.app().toast_dismissed);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn text_field_utf8_editing_selection_word_nav_undo_redo_and_clipboard() {
    struct FieldApp {
        text: String,
        rect: RectF,
        changed_count: usize,
        submitted: bool,
    }
    impl App for FieldApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                let r = ui.text_field("Title", &mut self.text);
                self.rect = r.rect;
                if r.changed {
                    self.changed_count += 1;
                }
                if r.focused
                    && (ui.input().key_pressed(KEY_ENTER) || ui.input().key_pressed(KEY_KPENTER))
                {
                    self.submitted = true;
                }
            });
        }
    }

    let mut test = TestApp::new(
        FieldApp {
            text: String::from("héllo world"),
            rect: ZERO_RECT,
            changed_count: 0,
            submitted: false,
        },
        cfg(420.0, 140.0),
    )
    .expect("create FieldApp");

    let r = test.app().rect;
    // Hover should set Text pointer shape.
    test.move_to(r.x + 20.0, r.y + r.h * 0.5);
    assert_eq!(test.pointer_shape(), PointerShape::Text);

    // Focus field, jump to End, append UTF-8 text.
    click_rect_center(&mut test, r);
    test.press_key(KEY_END, Modifiers::NONE);
    test.type_text(" café 🚀");
    assert_eq!(test.app().text, "héllo world café 🚀");

    // Backspace deletes the full 4-byte emoji cleanly.
    test.press_key(KEY_BACKSPACE, Modifiers::NONE);
    assert_eq!(test.app().text, "héllo world café ");

    // Ctrl+Backspace deletes trailing space + "café".
    test.press_key(KEY_BACKSPACE, CTRL);
    assert_eq!(test.app().text, "héllo world ");

    // Ctrl+Z undoes, Ctrl+Y redoes.
    test.press_shortcut("Ctrl+Z").expect("Ctrl+Z");
    assert_eq!(test.app().text, "héllo world café ");
    test.press_shortcut("Ctrl+Y").expect("Ctrl+Y");
    assert_eq!(test.app().text, "héllo world ");
    test.press_key(KEY_Z, CTRL);
    assert_eq!(test.app().text, "héllo world café ");

    // Select all + Copy emits SetClipboard (press_shortcut checks the Pressed frame's commands).
    test.press_shortcut("Ctrl+A").expect("Ctrl+A");
    test.press_shortcut("Ctrl+C").expect("Ctrl+C");
    assert!(
        test.last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::SetClipboard(t) if t == "héllo world café ")),
        "Ctrl+C should emit selected UTF-8 text"
    );

    // Cut clears buffer and emits SetClipboard.
    test.press_shortcut("Ctrl+X").expect("Ctrl+X");
    assert_eq!(test.app().text, "");
    assert!(
        test.last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::SetClipboard(t) if t == "héllo world café ")),
        "Ctrl+X should emit cut UTF-8 text"
    );

    // Paste requests clipboard, and incoming Clipboard sanitizes newlines.
    test.press_shortcut("Ctrl+V").expect("Ctrl+V");
    assert!(
        test.last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::RequestClipboard))
    );
    test.send_event(UiEvent::Clipboard(String::from("line1\r\nline2\tαβ")));
    assert_eq!(test.app().text, "line1 line2 αβ");

    // Home, Shift+Ctrl+Right selects first word, Delete removes it.
    test.press_key(KEY_HOME, Modifiers::NONE);
    test.press_key(KEY_RIGHT, CTRL_SHIFT);
    test.press_key(KEY_DELETE, Modifiers::NONE);
    assert_eq!(test.app().text, " line2 αβ");

    // Enter sets submitted (and not earlier edits).
    assert!(!test.app().submitted);
    test.press_key(KEY_ENTER, Modifiers::NONE);
    assert!(test.app().submitted);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn text_field_password_clear_button_scroll_search_and_disabled() {
    struct AdvFieldApp {
        secret: String,
        query: String,
        long_text: String,
        locked: String,
        secret_rect: RectF,
        search_rect: RectF,
        long_rect: RectF,
        locked_rect: RectF,
    }
    impl App for AdvFieldApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(10.0, 16.0), |ui| {
                let s = ui.text_field_with(
                    "Password",
                    &mut self.secret,
                    &TextFieldOptions::default()
                        .password(true)
                        .placeholder("Enter secret"),
                );
                self.secret_rect = s.rect;

                let (q, _) = ui.search_field_with_results(
                    &mut self.query,
                    "Filter...",
                    &["ferrite-core", "ferrite-ui"],
                );
                self.search_rect = q.rect;

                let l = ui.text_field_with(
                    "Long",
                    &mut self.long_text,
                    &TextFieldOptions::default().clear_button(true).icon("edit"),
                );
                self.long_rect = l.rect;

                ui.with_disabled(true, |ui| {
                    self.locked_rect = ui.text_field("Readonly", &mut self.locked).rect;
                });
            });
        }
    }

    let mut test = TestApp::new(
        AdvFieldApp {
            secret: String::from("topsecret"),
            query: String::from("ferrite"),
            long_text: String::from(
                "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_long_tail",
            ),
            locked: String::from("immutable"),
            secret_rect: ZERO_RECT,
            search_rect: ZERO_RECT,
            long_rect: ZERO_RECT,
            locked_rect: ZERO_RECT,
        },
        cfg(320.0, 320.0),
    )
    .expect("create AdvFieldApp");

    // Password field suppresses clipboard copy while masked.
    let sr = test.app().secret_rect;
    test.click_at(sr.x + 20.0, sr.y + sr.h * 0.5);
    test.press_shortcut("Ctrl+A").expect("Ctrl+A");
    test.press_shortcut("Ctrl+C").expect("Ctrl+C");
    assert!(
        !test
            .last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::SetClipboard(_))),
        "masked password field must not copy plaintext to clipboard"
    );

    // Clicking the right-hand reveal eye toggles plaintext mode.
    test.click_at(sr.x + sr.w - 14.0, sr.y + sr.h * 0.5);
    test.press_shortcut("Ctrl+A").expect("Ctrl+A");
    test.press_shortcut("Ctrl+C").expect("Ctrl+C");
    assert!(
        test.last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::SetClipboard(t) if t == "topsecret")),
        "revealed password field should allow copy"
    );

    // Search field clear button empties query.
    let qr = test.app().search_rect;
    test.click_at(qr.x + qr.w - 12.0, qr.y + qr.h * 0.5);
    assert_eq!(test.app().query, "");

    // Long field scrolls horizontally to caret at End, then clear button empties it.
    let lr = test.app().long_rect;
    test.click_at(lr.x + 40.0, lr.y + lr.h * 0.5);
    test.press_key(KEY_END, Modifiers::NONE);
    test.type_text("!");
    assert!(test.app().long_text.ends_with('!'));
    test.click_at(lr.x + lr.w - 12.0, lr.y + lr.h * 0.5);
    assert_eq!(test.app().long_text, "");

    // Disabled text field ignores clicks and typing.
    let dr = test.app().locked_rect;
    click_rect_center(&mut test, dr);
    test.type_text("hack");
    assert_eq!(test.app().locked, "immutable");
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn text_area_multiline_navigation_editing_scroll_and_damage() {
    struct AreaApp {
        buf: EditBuffer,
        rect: RectF,
        disabled: bool,
    }
    impl App for AreaApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 12.0), |ui| {
                ui.with_disabled(self.disabled, |ui| {
                    self.rect = ui.text_area(Id::new("editor"), &mut self.buf, 120.0).rect;
                });
            });
        }
    }

    let mut initial = String::new();
    for i in 1..=16 {
        initial.push_str(&format!("Line {i:02} alpha beta γδ\n"));
    }
    let mut test = TestApp::new(
        AreaApp {
            buf: EditBuffer::from_text(&initial),
            rect: ZERO_RECT,
            disabled: false,
        },
        cfg(420.0, 200.0),
    )
    .expect("create AreaApp");

    let r = test.app().rect;
    click_rect_center(&mut test, r);

    // Ctrl+Home moves to start, type a heading + Enter.
    test.press_key(KEY_HOME, CTRL);
    test.type_text("HEADER");
    test.press_key(KEY_ENTER, Modifiers::NONE);
    assert!(test.app().buf.as_str().starts_with("HEADER\nLine 01"));

    // Navigate down, Shift+End selects rest of line, Copy emits SetClipboard.
    test.press_key(KEY_HOME, Modifiers::NONE);
    test.press_key(KEY_END, SHIFT);
    test.press_shortcut("Ctrl+C").expect("Ctrl+C");
    assert!(
        test.last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::SetClipboard(t) if t.starts_with("Line 01"))),
        "text_area Ctrl+C should copy selected line"
    );

    // Ctrl+End jumps to bottom and scrolls viewport; PageUp navigates back up.
    test.press_key(KEY_END, CTRL);
    test.type_text("TAIL");
    assert!(test.app().buf.as_str().ends_with("TAIL"));
    test.press_key(KEY_PAGEUP, Modifiers::NONE);
    test.press_key(KEY_UP, Modifiers::NONE);
    test.press_key(KEY_DOWN, Modifiers::NONE);
    test.scroll(0.0, 60.0);

    // Double-click selects word.
    test.double_click_at(r.x + 30.0, r.y + 18.0);
    assert!(!test.app().buf.selected_text().is_empty());

    // Undo reverts last insertion.
    test.press_key(KEY_Z, CTRL);
    assert!(!test.app().buf.as_str().ends_with("TAIL"));

    // Disabled state blocks further typing.
    test.app_mut().disabled = true;
    test.step();
    let before = test.app().buf.as_str().to_string();
    test.type_text("SHOULD_NOT_INSERT");
    assert_eq!(test.app().buf.as_str(), before);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn combo_box_menu_bar_and_context_menu_with_submenu() {
    struct MenuApp {
        combo_idx: usize,
        bar_clicked: Option<usize>,
        bar_item_clicked: Option<(usize, usize)>,
        ctx_open: bool,
        ctx_choice: Option<usize>,
        combo_rect: RectF,
    }
    impl App for MenuApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let file_items = [
                MenuItem::new("New").shortcut("Ctrl+N").icon("file"),
                MenuItem::separator(),
                MenuItem::new("Save").shortcut("Ctrl+S").checked(true),
                MenuItem::new("Locked").enabled(false),
            ];
            let edit_items = [MenuItem::new("Undo").shortcut("Ctrl+Z")];
            if let Some(pair) =
                ui.menu_bar_with_items(&[("File", &file_items), ("Edit", &edit_items)])
            {
                self.bar_item_clicked = Some(pair);
            }
            ui.column_with(col(12.0, 16.0), |ui| {
                if let Some(idx) = ui.menu_bar(&["View", "Help"]) {
                    self.bar_clicked = Some(idx);
                }
                let cr = ui.combo_box(
                    "Theme",
                    &["Core Light", "Core Dark", "High Contrast"],
                    &mut self.combo_idx,
                );
                self.combo_rect = cr.rect;
            });
            let ctx_items = [
                MenuItem::new("Cut").shortcut("Ctrl+X"),
                MenuItem::separator(),
                MenuItem::new("Disabled").enabled(false),
                MenuItem::new("Transform").submenu(vec![
                    MenuItem::new("Rotate 90"),
                    MenuItem::new("Flip Horizontal"),
                ]),
                MenuItem::new("Paste").shortcut("Ctrl+V"),
            ];
            if let Some(idx) = ui.context_menu_at(
                Id::new("ctx_menu"),
                RectF::new(140.0, 140.0, 1.0, 1.0),
                &mut self.ctx_open,
                &ctx_items,
            ) {
                self.ctx_choice = Some(idx);
            }
        }
    }

    let mut test = TestApp::new(
        MenuApp {
            combo_idx: 0,
            bar_clicked: None,
            bar_item_clicked: None,
            ctx_open: false,
            ctx_choice: None,
            combo_rect: ZERO_RECT,
        },
        cfg(520.0, 420.0),
    )
    .expect("create MenuApp");

    // Combo box: open popup, verify overlay renders independently, select item via click.
    let cr = test.app().combo_rect;
    click_rect_center(&mut test, cr);
    assert!(test.overlays().iter().any(|o| o.is_popup()));
    let ov_id = test.overlays()[0].id();
    let ov_surf = test.render_overlay(ov_id).expect("render combo overlay");
    assert!(ov_surf.width_px() > 0 && ov_surf.height_px() > 0);
    let dark_rect = test.widget_rect("Core Dark").expect("Core Dark in popup");
    click_rect_center(&mut test, dark_rect);
    assert_eq!(test.app().combo_idx, 1);

    // Combo box keyboard navigation.
    click_rect_center(&mut test, cr);
    test.press_key(KEY_DOWN, Modifiers::NONE);
    test.press_key(KEY_ENTER, Modifiers::NONE);
    assert_eq!(test.app().combo_idx, 2);

    // Simple menu_bar click.
    test.click_label("Help").expect("click Help");
    assert_eq!(test.app().bar_clicked, Some(1));

    // menu_bar_with_items: open File dropdown, ignore disabled, select Save.
    test.click_label("File").expect("open File menu");
    let locked_rect = test.widget_rect("Locked").expect("Locked item");
    click_rect_center(&mut test, locked_rect);
    assert_eq!(
        test.app().bar_item_clicked,
        None,
        "disabled item must not activate"
    );
    let save_rect = test.widget_rect("Save").expect("Save item");
    click_rect_center(&mut test, save_rect);
    assert_eq!(test.app().bar_item_clicked, Some((0, 2)));

    // Context menu: keyboard navigation skips separator & disabled, opens submenu via Right, closes on Escape.
    test.app_mut().ctx_open = true;
    test.step();
    assert!(test.overlays().iter().any(|o| o.is_popup()));
    test.press_key(KEY_DOWN, Modifiers::NONE);
    test.press_key(KEY_DOWN, Modifiers::NONE);
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    assert!(
        test.find_by_label("Rotate 90").is_some(),
        "submenu items should appear when submenu opens"
    );
    // Escape closes submenu first, keeping parent menu open.
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert!(
        test.app().ctx_open,
        "first Escape should close only the submenu"
    );
    assert!(test.find_by_label("Rotate 90").is_none());

    // Select Paste via click.
    let paste_rect = test.widget_rect("Paste").expect("Paste item");
    click_rect_center(&mut test, paste_rect);
    assert_eq!(test.app().ctx_choice, Some(4));
    assert!(!test.app().ctx_open);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn list_sidebar_and_table_header_sort_and_resize() {
    struct DataApp {
        selected_row: usize,
        nav: usize,
        sort_col: Option<usize>,
        order: SortOrder,
        widths: [f32; 3],
        resized: bool,
    }
    impl App for DataApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 12.0), |ui| {
                if ui.sidebar_item("Files", "folder", self.nav == 0).clicked {
                    self.nav = 0;
                }
                if ui
                    .sidebar_item("Settings", "settings", self.nav == 1)
                    .clicked
                {
                    self.nav = 1;
                }
                if ui
                    .list_item("alpha.rs", Some("file"), self.selected_row == 0)
                    .clicked
                {
                    self.selected_row = 0;
                }
                if ui
                    .list_item("beta.rs", None, self.selected_row == 1)
                    .clicked
                {
                    self.selected_row = 1;
                }
                let static_cols = [
                    TableColumn {
                        title: "StaticName",
                        width: 140.0,
                        sortable: true,
                        resizable: false,
                    },
                    TableColumn {
                        title: "StaticNotes",
                        width: 100.0,
                        sortable: false,
                        resizable: false,
                    },
                ];
                if let Some(col_idx) = ui.table_header(&static_cols, self.sort_col, self.order) {
                    if self.sort_col == Some(col_idx) {
                        self.order = match self.order {
                            SortOrder::Ascending => SortOrder::Descending,
                            SortOrder::Descending => SortOrder::Ascending,
                        };
                    } else {
                        self.sort_col = Some(col_idx);
                        self.order = SortOrder::Ascending;
                    }
                }
                let mut cols = [
                    TableColumn {
                        title: "Name",
                        width: self.widths[0],
                        sortable: true,
                        resizable: true,
                    },
                    TableColumn {
                        title: "Size",
                        width: self.widths[1],
                        sortable: true,
                        resizable: true,
                    },
                    TableColumn {
                        title: "Notes",
                        width: self.widths[2],
                        sortable: false,
                        resizable: false,
                    },
                ];
                let (clicked_col, did_resize) = ui.table_header_resizable(
                    Id::new("res_tbl"),
                    &mut cols,
                    self.sort_col,
                    self.order,
                );
                if did_resize {
                    self.resized = true;
                    self.widths = [cols[0].width, cols[1].width, cols[2].width];
                }
                if let Some(col_idx) = clicked_col {
                    if self.sort_col == Some(col_idx) {
                        self.order = match self.order {
                            SortOrder::Ascending => SortOrder::Descending,
                            SortOrder::Descending => SortOrder::Ascending,
                        };
                    } else {
                        self.sort_col = Some(col_idx);
                        self.order = SortOrder::Ascending;
                    }
                }
            });
        }
    }

    let mut test = TestApp::new(
        DataApp {
            selected_row: 0,
            nav: 0,
            sort_col: None,
            order: SortOrder::Ascending,
            widths: [140.0, 90.0, 100.0],
            resized: false,
        },
        cfg(520.0, 320.0),
    )
    .expect("create DataApp");

    test.click_label("Settings").expect("click sidebar");
    assert_eq!(test.app().nav, 1);
    test.click_label("beta.rs").expect("click list item");
    assert_eq!(test.app().selected_row, 1);

    // Click sortable column header cycles Ascending -> Descending.
    test.click_label("Name").expect("sort Name asc");
    assert_eq!(test.app().sort_col, Some(0));
    assert_eq!(test.app().order, SortOrder::Ascending);
    test.click_label("Name").expect("sort Name desc");
    assert_eq!(test.app().sort_col, Some(0));
    assert_eq!(test.app().order, SortOrder::Descending);

    // Non-sortable column does not change sort state.
    test.click_label("Notes").expect("click Notes");
    assert_eq!(test.app().sort_col, Some(0));
    assert_eq!(test.app().order, SortOrder::Descending);

    // Drag first column divider right by +40px, then far left to test minimum width clamp.
    let name_rect = test.widget_rect("Name").expect("Name header rect");
    let div_x = name_rect.x + name_rect.w;
    let div_y = name_rect.y + name_rect.h * 0.5;
    test.drag(Point::new(div_x, div_y), Point::new(div_x + 40.0, div_y));
    assert!(test.app().resized, "dragging divider should resize column");
    assert!(
        (test.app().widths[0] - 180.0).abs() < 4.0,
        "expected width ~180, got {}",
        test.app().widths[0]
    );
    let div_x2 = name_rect.x + test.app().widths[0];
    test.drag(
        Point::new(div_x2, div_y),
        Point::new(name_rect.x + 10.0, div_y),
    );
    assert!(
        test.app().widths[0] >= 48.0 && test.app().widths[0] <= 64.0,
        "expected clamped min width, got {}",
        test.app().widths[0]
    );
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn image_view_line_chart_bar_meter_and_color_picker() {
    struct VisualApp {
        img: Image,
        color: Color,
        picker_rect: RectF,
    }
    impl App for VisualApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let colors = *ui.colors();
            ui.column_with(col(10.0, 12.0), |ui| {
                ui.image_view(&self.img, Size::new(48.0, 32.0));
                let s1 = [1.0, 3.0, 2.5, 5.0, 4.2];
                let s2 = [2.0, f32::NAN, 3.5, 3.5, 6.0];
                let series = [
                    ChartSeries {
                        label: "CPU",
                        values: &s1,
                        color: colors.accent,
                    },
                    ChartSeries {
                        label: "Mem",
                        values: &s2,
                        color: colors.ok,
                    },
                ];
                ui.line_chart(&series, Size::new(260.0, 100.0));
                ui.line_chart(&[], Size::new(160.0, 50.0));
                ui.bar_meter("Disk", 0.72);
                ui.bar_meter("Thermal", 0.95);
                self.picker_rect = ui.color_picker("Accent", &mut self.color).rect;
            });
        }
    }

    let mut pixels = vec![0xFF336699u32; 8 * 8];
    pixels[0] = 0xFFFF0000;
    let img = Image::from_pixels(8, 8, pixels).expect("synthetic image");

    let mut test = TestApp::new(
        VisualApp {
            img,
            color: Color::rgb(0x22, 0x66, 0xCC),
            picker_rect: ZERO_RECT,
        },
        cfg(480.0, 480.0),
    )
    .expect("create VisualApp");

    // Open color picker popup.
    let pr = test.app().picker_rect;
    click_rect_center(&mut test, pr);
    assert!(test.overlays().iter().any(|o| o.is_popup()));
    let popup_rect = test.overlays()[0].rect;

    // Click inside the SV square near top-right (high S, high V).
    test.click_at(popup_rect.x + popup_rect.w - 30.0, popup_rect.y + 30.0);
    let after_sv = test.app().color;
    // Click the Copper preset swatch by recorded label.
    test.click_label("Copper").expect("click Copper swatch");
    let after_preset = test.app().color;
    assert_ne!(
        (after_sv.r, after_sv.g, after_sv.b),
        (after_preset.r, after_preset.g, after_preset.b),
        "preset swatch should change selected color"
    );

    // Dismiss popup via Escape.
    test.press_key(KEY_ESC, Modifiers::NONE);
    test.step();
    assert!(test.overlays().is_empty());
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn message_box_modal_buttons_and_escape() {
    struct MsgApp {
        open: bool,
        buttons: MessageBoxButtons,
        result: MessageBoxResult,
    }
    impl App for MsgApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                ui.label("Background content");
            });
            if self.open {
                let res = ui.message_box(
                    "Confirm Action",
                    "Remove this file permanently?",
                    self.buttons,
                );
                if res != MessageBoxResult::None {
                    self.result = res;
                    self.open = false;
                }
            }
        }
    }

    let mut test = TestApp::new(
        MsgApp {
            open: true,
            buttons: MessageBoxButtons::OkCancel,
            result: MessageBoxResult::None,
        },
        cfg(520.0, 360.0),
    )
    .expect("create MsgApp");

    assert!(
        test.overlays().iter().any(|o| !o.is_popup()),
        "modal dialog overlay expected"
    );
    let ov_id = test.overlays()[0].id();
    let ov_surf = test.render_overlay(ov_id).expect("render dialog overlay");
    assert!(ov_surf.width_px() > 100 && ov_surf.height_px() > 60);

    test.click_label("OK").expect("click OK");
    assert_eq!(test.app().result, MessageBoxResult::Ok);
    assert!(!test.app().open);

    // Reopen with YesNoCancel and dismiss with Escape -> Cancel.
    test.app_mut().buttons = MessageBoxButtons::YesNoCancel;
    test.app_mut().result = MessageBoxResult::None;
    test.app_mut().open = true;
    test.step();
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert_eq!(test.app().result, MessageBoxResult::Cancel);
    test.assert_damage_matches_full().expect("damage matches");
}

#[test]
fn file_chooser_real_fs_browse_hidden_and_save() {
    let base_dir = String::from("/tmp/fe_ui_file_chooser_test");
    let sub_dir = format!("{base_dir}/notes");
    let file_a = format!("{base_dir}/readme.txt");
    let hidden_f = format!("{base_dir}/.secret");
    let sub_file = format!("{sub_dir}/todo.md");

    let _ = fs::remove_file(&sub_file);
    let _ = fs::remove_dir(&sub_dir);
    let _ = fs::remove_file(&file_a);
    let _ = fs::remove_file(&hidden_f);
    let _ = fs::remove_dir(&base_dir);

    fs::create_dir(&base_dir).expect("create temp test dir");
    fs::create_dir(&sub_dir).expect("create temp subdir");
    fs::write(&file_a, b"hello").expect("write readme");
    fs::write(&hidden_f, b"hidden").expect("write dotfile");
    fs::write(&sub_file, b"todo").expect("write subfile");

    struct ChooserApp {
        open: bool,
        mode: FileChooserMode,
        path: String,
        result: Option<FileChooserResult>,
    }
    impl App for ChooserApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 12.0), |ui| {
                ui.label("Host window");
            });
            if self.open {
                let r = ui.file_chooser(self.mode, &mut self.path);
                if r != FileChooserResult::Pending {
                    self.result = Some(r);
                    self.open = false;
                }
            }
        }
    }

    let mut test = TestApp::new(
        ChooserApp {
            open: true,
            mode: FileChooserMode::OpenFile,
            path: base_dir.clone(),
            result: None,
        },
        cfg(640.0, 480.0),
    )
    .expect("create ChooserApp");

    // Visible entries show subdir and readme.txt, but hide .secret by default.
    assert!(
        test.find_by_label("notes").is_some(),
        "subdir should be listed"
    );
    assert!(
        test.find_by_label("readme.txt").is_some(),
        "file should be listed"
    );
    assert!(
        test.find_by_label(".secret").is_none(),
        "hidden file should be filtered"
    );

    // Toggle Hidden checkbox to reveal .secret.
    test.click_label("Hidden").expect("toggle hidden");
    assert!(
        test.find_by_label(".secret").is_some(),
        "hidden file should appear"
    );

    // Click notes to enter subdirectory (and render the requested repaint), then click Parent folder.
    test.click_label("notes").expect("enter notes subdir");
    test.step();
    assert!(
        test.find_by_label("todo.md").is_some(),
        "should see subdir file"
    );
    test.click_label("Parent folder")
        .expect("click Parent folder");
    test.step();
    assert!(
        test.find_by_label("readme.txt").is_some(),
        "should return to parent dir"
    );

    // Click readme.txt and then Open.
    test.click_label("readme.txt").expect("select readme");
    test.click_label("Open").expect("confirm Open");
    assert_eq!(
        test.app().result,
        Some(FileChooserResult::Selected(file_a.clone()))
    );

    // ChooseDirectory mode returns directory path.
    test.app_mut().mode = FileChooserMode::ChooseDirectory;
    test.app_mut().path = base_dir.clone();
    test.app_mut().result = None;
    test.app_mut().open = true;
    test.step();
    test.click_label("Select").expect("click Select");
    assert_eq!(
        test.app().result,
        Some(FileChooserResult::Selected(base_dir.clone()))
    );

    // Cancel returns Cancelled.
    test.app_mut().mode = FileChooserMode::SaveFile;
    test.app_mut().path = base_dir.clone();
    test.app_mut().result = None;
    test.app_mut().open = true;
    test.step();
    test.click_label("Cancel").expect("click Cancel");
    assert_eq!(test.app().result, Some(FileChooserResult::Cancelled));

    let _ = fs::remove_file(&sub_file);
    let _ = fs::remove_dir(&sub_dir);
    let _ = fs::remove_file(&file_a);
    let _ = fs::remove_file(&hidden_f);
    let _ = fs::remove_dir(&base_dir);
}

#[test]
fn widget_gallery_themes_scales_and_damage() {
    struct GalleryApp {
        checked: bool,
        toggled: bool,
        radio: usize,
        seg: usize,
        slider: f32,
        num: f64,
        tab: usize,
        expanded: bool,
        text: String,
        query: String,
        buf: EditBuffer,
        combo: usize,
        sort: Option<(usize, SortOrder)>,
        color: Color,
    }
    impl App for GalleryApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let colors = *ui.colors();
            ui.menu_bar(&["File", "Edit", "View", "Help"]);
            ui.split_pane(
                Id::new("gallery_split"),
                crate::geom::Direction::Horizontal,
                0.50,
                |ui| {
                    ui.column_with(StackLayout::column(8.0).padding(Edges::all(12.0)), |ui| {
                        ui.heading("Ferrite Widget Gallery");
                        ui.row_with(row(6.0), |ui| {
                            ui.button("Default");
                            ui.primary_button("Primary");
                            ui.danger_button("Delete");
                            ui.flat_button("Flat");
                            ui.icon_button("settings", "Settings");
                        });
                        ui.row_with(row(12.0), |ui| {
                            ui.checkbox("Enable cache", &mut self.checked);
                            ui.toggle("Auto-save", &mut self.toggled);
                        });
                        ui.row_with(row(10.0), |ui| {
                            if ui.radio("Alpha", self.radio == 0).clicked {
                                self.radio = 0;
                            }
                            if ui.radio("Beta", self.radio == 1).clicked {
                                self.radio = 1;
                            }
                        });
                        ui.segmented_control(&["List", "Grid", "Split"], &mut self.seg);
                        ui.slider("Brightness", &mut self.slider, 0.0, 100.0);
                        ui.number_field("Threads", &mut self.num, 1.0, 32.0);
                        ui.row_with(row(8.0), |ui| {
                            ui.progress_bar(0.68);
                            ui.spinner();
                        });
                        ui.tabs(&["Overview", "Details", "Logs"], &mut self.tab);
                        ui.breadcrumbs(&["System", "Hardware", "GPIO"]);
                        ui.row_with(row(6.0), |ui| {
                            ui.badge("Ready", BadgeTone::Ok);
                            ui.badge("Beta", BadgeTone::Accent);
                            ui.badge("Warn", BadgeTone::Warn);
                            ui.badge("Error", BadgeTone::Danger);
                        });
                        ui.toast("Configuration applied successfully", ToastKind::Ok);
                    });
                },
                |ui| {
                    ui.column_with(StackLayout::column(8.0).padding(Edges::all(12.0)), |ui| {
                        ui.section_title("Inputs & Data");
                        ui.text_field_with(
                            "Host",
                            &mut self.text,
                            &TextFieldOptions::default().clear_button(true),
                        );
                        ui.search_field_with_results(
                            &mut self.query,
                            "Search widgets...",
                            &["gpio", "spi"],
                        );
                        ui.combo_box(
                            "Profile",
                            &["Balanced", "Performance", "Quiet"],
                            &mut self.combo,
                        );
                        ui.text_area(Id::new("gallery_notes"), &mut self.buf, 86.0);
                        ui.card(|ui| {
                            ui.collapsible("Navigation", &mut self.expanded, |ui| {
                                ui.sidebar_item("Dashboard", "home", true);
                                ui.list_item("config.toml", Some("file"), false);
                            });
                        });
                        let cols = [
                            TableColumn {
                                title: "Name",
                                width: 120.0,
                                sortable: true,
                                resizable: true,
                            },
                            TableColumn {
                                title: "Usage",
                                width: 90.0,
                                sortable: true,
                                resizable: true,
                            },
                        ];
                        let (sc, so) = match self.sort {
                            Some((c, o)) => (Some(c), o),
                            None => (None, SortOrder::Ascending),
                        };
                        ui.table_header(&cols, sc, so);
                        let v1 = [12.0, 28.0, 22.0, 45.0, 38.0, 52.0];
                        let v2 = [8.0, 15.0, 19.0, 21.0, 29.0, 34.0];
                        let series = [
                            ChartSeries {
                                label: "CPU",
                                values: &v1,
                                color: colors.accent,
                            },
                            ChartSeries {
                                label: "NPU",
                                values: &v2,
                                color: colors.ok,
                            },
                        ];
                        ui.line_chart(&series, Size::new(280.0, 84.0));
                        ui.bar_meter("Memory", 0.62);
                        ui.color_picker("Accent", &mut self.color);
                    });
                },
            );
            ui.status_bar("Connected", "60 fps");
        }
    }

    let dump_dir = fe_ulib::env::var("FE_UI_DUMP_PNG_DIR").ok();
    let themes = [
        ("light", ThemeId::CoreLight),
        ("dark", ThemeId::CoreDark),
        ("high_contrast", ThemeId::HighContrast),
    ];
    let scales = [("1x", 1.0_f32), ("1.5x", 1.5_f32)];

    for (tname, tid) in themes {
        for (sname, scale) in scales {
            let mut test = TestApp::new(
                GalleryApp {
                    checked: true,
                    toggled: true,
                    radio: 0,
                    seg: 1,
                    slider: 64.0,
                    num: 4.0,
                    tab: 0,
                    expanded: true,
                    text: String::from("pi4-node.local"),
                    query: String::from("gpio"),
                    buf: EditBuffer::from_text("Line 1: Ferrite OS\nLine 2: AArch64 Rust"),
                    combo: 1,
                    sort: Some((0, SortOrder::Ascending)),
                    color: Color::rgb(0x2B, 0x7A, 0xFF),
                },
                TestConfig::new(920.0, 680.0)
                    .theme(Theme::new(tid, Accent::Cobalt, fe_theme::DEFAULT_FONT_SIZE))
                    .scale(scale),
            )
            .expect("create gallery");

            // Interact to exercise incremental damage redraw on every theme/scale.
            test.click_label("Enable cache").expect("toggle check");
            test.click_label("Details").expect("switch tab");
            test.assert_damage_matches_full()
                .expect("gallery incremental damage must match full render");

            let png = test.encode_png().expect("encode gallery png");
            assert!(png.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));

            if let Some(ref dir) = dump_dir {
                let path = format!("{dir}/gallery_{tname}_{sname}.png");
                test.save_png(&path).expect("dump gallery png");
            }
        }
    }
}

#[test]
fn button_with_menu_state_isolation_toggle_close_and_submenu() {
    struct MenuBtnApp {
        choice: Option<usize>,
    }
    impl App for MenuBtnApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                let items = [
                    MenuItem::new("New"),
                    MenuItem::new("Transform")
                        .submenu(vec![MenuItem::new("Flip"), MenuItem::new("Rotate")]),
                    MenuItem::new("Close"),
                ];
                if let Some(idx) = ui.button_with_menu("Tools", &items) {
                    self.choice = Some(idx);
                }
            });
        }
    }

    let mut test =
        TestApp::new(MenuBtnApp { choice: None }, cfg(480.0, 320.0)).expect("create MenuBtnApp");
    let btn_rect = test.widget_rect("Tools").expect("Tools button rect");

    // Open menu, navigate with keyboard to Transform, open submenu via Right, and click Flip.
    click_rect_center(&mut test, btn_rect);
    assert!(test.overlays().iter().any(|o| o.is_popup()));
    test.press_key(KEY_DOWN, Modifiers::NONE);
    test.press_key(KEY_DOWN, Modifiers::NONE);
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    let flip_rect = test
        .widget_rect("Flip")
        .expect("submenu Flip should open via persisted PopupMenuState");
    click_rect_center(&mut test, flip_rect);
    assert_eq!(test.app().choice, Some(1));
    test.step();
    assert!(
        test.overlays().is_empty(),
        "submenu activation should close popup"
    );

    // Toggle-close by clicking the anchor button again.
    click_rect_center(&mut test, btn_rect);
    assert!(test.overlays().iter().any(|o| o.is_popup()));
    click_rect_center(&mut test, btn_rect);
    assert!(
        test.overlays().is_empty(),
        "clicking anchor button while open should toggle-close the menu"
    );

    // Outside click dismisses popup.
    click_rect_center(&mut test, btn_rect);
    assert!(test.overlays().iter().any(|o| o.is_popup()));
    test.click_at(440.0, 290.0);
    assert!(
        test.overlays().is_empty(),
        "clicking outside anchor and popup should close menu"
    );

    // Escape dismisses popup.
    click_rect_center(&mut test, btn_rect);
    assert!(test.overlays().iter().any(|o| o.is_popup()));
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert!(test.overlays().is_empty(), "Escape should close menu");
}

#[test]
fn slider_keyboard_enter_space_nan_and_equal_bounds() {
    struct SliderEdgeApp {
        val: f32,
        deg_val: f32,
        changed_count: usize,
        val_rect: RectF,
        deg_rect: RectF,
    }
    impl App for SliderEdgeApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(10.0, 16.0), |ui| {
                let r1 = ui.slider("Main", &mut self.val, 0.0, 100.0);
                self.val_rect = r1.rect;
                if r1.changed {
                    self.changed_count += 1;
                }
                let r2 = ui.slider("Locked", &mut self.deg_val, 42.0, 42.0);
                self.deg_rect = r2.rect;
            });
        }
    }

    let mut test = TestApp::new(
        SliderEdgeApp {
            val: 50.0,
            deg_val: 42.0,
            changed_count: 0,
            val_rect: ZERO_RECT,
            deg_rect: ZERO_RECT,
        },
        cfg(360.0, 180.0),
    )
    .expect("create SliderEdgeApp");

    let r1 = test.app().val_rect;
    // Focus slider via Tab and move pointer over far-left of track.
    test.press_key(KEY_TAB, Modifiers::NONE);
    test.move_to(r1.x + 2.0, r1.y + r1.h * 0.5);
    let before = test.app().changed_count;
    test.press_key(KEY_ENTER, Modifiers::NONE);
    test.press_key(KEY_SPACE, Modifiers::NONE);
    assert!(
        (test.app().val - 50.0).abs() < 1e-4,
        "Enter/Space must not snap slider to pointer position, got {}",
        test.app().val
    );
    assert_eq!(test.app().changed_count, before);

    // Pressing outside the slider and releasing over it must not snap the value.
    let before_outside = test.app().changed_count;
    let slider_y = r1.y + r1.h * 0.5;
    test.mouse_down(r1.right() + 24.0, slider_y, PointerButton::Primary);
    test.move_to(r1.x + 12.0, slider_y);
    test.mouse_up(r1.x + 12.0, slider_y, PointerButton::Primary);
    assert!(
        (test.app().val - 50.0).abs() < 1e-4,
        "releasing an outside drag over slider must leave value unchanged, got {}",
        test.app().val
    );
    assert_eq!(
        test.app().changed_count,
        before_outside,
        "releasing an outside drag over slider must leave changed == false"
    );

    // NaN value recovers on pointer interaction.
    test.app_mut().val = f32::NAN;
    test.step();
    test.click_at(r1.x + 80.0, r1.y + r1.h * 0.5);
    assert!(
        test.app().val.is_finite() && (0.0..=100.0).contains(&test.app().val),
        "pointer click must recover NaN slider value"
    );

    // NaN value recovers on keyboard interaction.
    test.app_mut().val = f32::NAN;
    test.step();
    test.press_key(KEY_HOME, Modifiers::NONE);
    assert!(
        test.app().val.is_finite() && (test.app().val - 0.0).abs() < 1e-4,
        "keyboard Home must recover NaN slider value"
    );

    // Degenerate lo == hi never exceeds hi on pointer drag or keyboard.
    let r2 = test.app().deg_rect;
    test.drag(
        Point::new(r2.x + 10.0, r2.y + r2.h * 0.5),
        Point::new(r2.right(), r2.y + r2.h * 0.5),
    );
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    test.press_key(KEY_END, Modifiers::NONE);
    assert!(
        test.app().deg_val == 42.0,
        "degenerate lo==hi slider must stay clamped at 42.0, got {}",
        test.app().deg_val
    );
}

#[test]
fn combo_box_scrolling_shrink_clamp_and_usize_max() {
    struct ComboEdgeApp {
        items: alloc::vec::Vec<&'static str>,
        selected: usize,
        combo_rect: RectF,
    }
    impl App for ComboEdgeApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                self.combo_rect = ui.combo_box("Items", &self.items, &mut self.selected).rect;
            });
        }
    }

    let items = vec![
        "Item 0", "Item 1", "Item 2", "Item 3", "Item 4", "Item 5", "Item 6", "Item 7", "Item 8",
        "Item 9", "Item 10", "Item 11", "Item 12", "Item 13", "Item 14",
    ];
    let mut test = TestApp::new(
        ComboEdgeApp {
            items,
            selected: 0,
            combo_rect: ZERO_RECT,
        },
        cfg(400.0, 420.0),
    )
    .expect("create ComboEdgeApp");

    let rect = test.app().combo_rect;
    click_rect_center(&mut test, rect);
    let popup_rect = test
        .overlays()
        .iter()
        .find(|o| o.is_popup())
        .expect("combo popup open")
        .rect;
    // Item 14 should not be rendered outside the 8-row viewport initially.
    assert!(
        test.find_by_label("Item 14").is_none(),
        "item beyond 8-row viewport should be clipped until scrolled"
    );

    // Keyboard End scrolls Item 14 into view inside the popup bounds so it can be clicked.
    test.press_key(KEY_END, Modifiers::NONE);
    let item14_rect = test
        .widget_rect("Item 14")
        .expect("Item 14 should scroll into view on KEY_END");
    assert!(
        item14_rect.y >= popup_rect.y && item14_rect.bottom() <= popup_rect.bottom() + 1.0,
        "scrolled Item 14 must lie within popup rect"
    );
    click_rect_center(&mut test, item14_rect);
    assert_eq!(test.app().selected, 14);

    // Reopen at selected=14, scroll up via wheel to reach Item 0, then shrink items while open.
    click_rect_center(&mut test, rect);
    test.move_to(popup_rect.x + 20.0, popup_rect.y + 20.0);
    test.scroll(0.0, 400.0);
    assert!(
        test.find_by_label("Item 0").is_some(),
        "wheel scroll should bring Item 0 into view"
    );

    // Shrink list to 2 items while open and press Down + Enter without panic or OOB.
    test.press_key(KEY_END, Modifiers::NONE);
    test.app_mut().items.truncate(2);
    test.press_key(KEY_DOWN, Modifiers::NONE);
    test.press_key(KEY_ENTER, Modifiers::NONE);
    assert!(
        test.app().selected < 2,
        "clamped selection must stay in bounds after shrink, got {}",
        test.app().selected
    );

    // Closed combo with selected = usize::MAX does not overflow on KEY_DOWN.
    test.app_mut().selected = usize::MAX;
    test.step();
    test.press_key(KEY_DOWN, Modifiers::NONE);
    assert_eq!(test.app().selected, 1);
}

#[test]
fn search_field_with_results_escape_persistence_height_and_changed() {
    struct SearchApp {
        query: String,
        chosen: Option<usize>,
        last_changed: bool,
        search_rect: RectF,
    }
    impl App for SearchApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                let results = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
                let (resp, pick) =
                    ui.search_field_with_results(&mut self.query, "Find...", &results);
                self.search_rect = resp.rect;
                self.last_changed = resp.changed;
                if pick.is_some() {
                    self.chosen = pick;
                }
                ui.button("Blur Target");
            });
        }
    }

    let mut test = TestApp::new(
        SearchApp {
            query: String::from("a"),
            chosen: None,
            last_changed: false,
            search_rect: ZERO_RECT,
        },
        cfg(360.0, 360.0),
    )
    .expect("create SearchApp");

    let sr = test.app().search_rect;
    test.click_at(sr.x + 20.0, sr.y + sr.h * 0.5);
    let popup_rect = test
        .overlays()
        .iter()
        .find(|o| o.is_popup())
        .expect("search results popup should open")
        .rect;
    let last_row = test.widget_rect("zeta").expect("6th search result");
    assert!(
        last_row.bottom() <= popup_rect.bottom() + 0.5,
        "popup height must fit 6 list_item rows without overflow: row bottom {} > popup bottom {}",
        last_row.bottom(),
        popup_rect.bottom()
    );

    // Escape closes popup and keeps it closed on subsequent frames while still focused.
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert!(test.overlays().is_empty(), "Escape must close search popup");
    test.step();
    assert!(
        test.overlays().is_empty(),
        "search popup must stay closed on next frame while focused"
    );

    // Typing a new character reopens the popup.
    test.type_text("l");
    assert!(
        test.overlays().iter().any(|o| o.is_popup()),
        "editing query must reopen dismissed search popup"
    );

    // Dismiss again, blur by focusing another control, and re-focus to reopen.
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert!(test.overlays().is_empty());
    test.click_label("Blur Target").expect("blur search field");
    test.click_at(sr.x + 20.0, sr.y + sr.h * 0.5);
    assert!(
        test.overlays().iter().any(|o| o.is_popup()),
        "re-focusing search field must reopen popup"
    );

    // Picking a result sets resp.changed = true and closes popup persistently.
    let beta_rect = test.widget_rect("beta").expect("beta result");
    click_rect_center(&mut test, beta_rect);
    assert_eq!(test.app().chosen, Some(1));
    assert_eq!(test.app().query, "beta");
    assert!(
        test.app().last_changed,
        "picking a search result must set resp.changed = true"
    );
    test.step();
    assert!(
        test.overlays().is_empty(),
        "popup must remain closed after choosing a result"
    );
}

#[test]
fn popup_menu_escape_no_flicker_hover_repaint_and_submenu_enter_guard() {
    struct SubmenuApp {
        open: bool,
        choice: Option<usize>,
    }
    impl App for SubmenuApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let items = [
                MenuItem::new("Copy"),
                MenuItem::new("More").submenu(vec![MenuItem::new("Sub A"), MenuItem::new("Sub B")]),
                MenuItem::new("Delete"),
            ];
            if let Some(idx) = ui.context_menu_at(
                Id::new("sub_test_menu"),
                RectF::new(20.0, 20.0, 1.0, 1.0),
                &mut self.open,
                &items,
            ) {
                self.choice = Some(idx);
            }
        }
    }

    let mut test = TestApp::new(
        SubmenuApp {
            open: true,
            choice: None,
        },
        cfg(480.0, 320.0),
    )
    .expect("create SubmenuApp");

    // Hovering submenu item opens submenu and requests a repaint.
    let more_rect = test.widget_rect("More").expect("More menu item");
    test.move_to(
        more_rect.x + more_rect.w * 0.5,
        more_rect.y + more_rect.h * 0.5,
    );
    assert!(
        test.find_by_label("Sub A").is_some(),
        "hovering submenu row should show submenu"
    );
    assert!(
        test.repaint_after().is_some(),
        "hovering submenu row should request repaint"
    );

    // Highlight Sub A inside submenu so it would be stale if not reset on reopen.
    test.press_key(KEY_DOWN, Modifiers::NONE);

    // With pointer stationary over More, Escape must close the submenu without hover reopening it.
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert!(test.app().open, "Escape must keep parent menu open");
    assert!(
        test.find_by_label("Sub A").is_none(),
        "Escape must close submenu even while pointer stays stationary over parent row"
    );
    assert!(
        test.find_by_label("Copy").is_some(),
        "parent menu must still render on the same Escape frame without vanishing"
    );

    // Reopen submenu with Enter on More: must NOT immediately activate stale Sub A on same frame.
    test.press_key(KEY_ENTER, Modifiers::NONE);
    assert!(
        test.app().open && test.app().choice.is_none(),
        "opening submenu via Enter must suppress child activation on the opening frame"
    );
    assert!(
        test.find_by_label("Sub A").is_some(),
        "submenu should be open after Enter on parent submenu item"
    );

    // With pointer still stationary over More, Left arrow must close submenu without hover reopen.
    test.press_key(KEY_LEFT, Modifiers::NONE);
    assert!(test.app().open, "Left arrow must keep parent menu open");
    assert!(
        test.find_by_label("Sub A").is_none(),
        "Left arrow must close submenu even while pointer stays stationary over parent row"
    );

    // Moving the pointer on More resumes hover-open behavior.
    test.move_to(
        more_rect.x + more_rect.w * 0.5 + 2.0,
        more_rect.y + more_rect.h * 0.5,
    );
    assert!(
        test.find_by_label("Sub A").is_some(),
        "moving pointer on parent row should reopen submenu on hover"
    );

    // Close submenu with Escape and reopen via Space: also must not activate child on same frame.
    test.press_key(KEY_ESC, Modifiers::NONE);
    test.press_key(KEY_SPACE, Modifiers::NONE);
    assert!(
        test.app().open && test.app().choice.is_none(),
        "opening submenu via Space must suppress child activation on the opening frame"
    );
}

#[test]
fn segmented_control_and_tabs_oob_clamp_and_modal_occlusion() {
    struct SegTabApp {
        seg: usize,
        tab: usize,
        show_modal: bool,
        seg_rect: RectF,
        tab_rect: RectF,
    }
    impl App for SegTabApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(10.0, 16.0), |ui| {
                self.seg_rect = ui
                    .segmented_control(&["One", "Two", "Three"], &mut self.seg)
                    .rect;
                self.tab_rect = ui.tabs(&["Alpha", "Beta", "Gamma"], &mut self.tab).rect;
            });
            if self.show_modal {
                let _ = ui.message_box("Modal", "Blocking dialog", MessageBoxButtons::Ok);
            }
        }
    }

    let mut test = TestApp::new(
        SegTabApp {
            seg: usize::MAX,
            tab: usize::MAX,
            show_modal: false,
            seg_rect: ZERO_RECT,
            tab_rect: ZERO_RECT,
        },
        cfg(480.0, 320.0),
    )
    .expect("create SegTabApp");

    // Focus first segment via Tab and press Right/Left with out-of-bounds initial value.
    test.press_key(KEY_TAB, Modifiers::NONE);
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    assert_eq!(test.app().seg, 0);
    test.press_key(KEY_LEFT, Modifiers::NONE);
    assert_eq!(test.app().seg, 2);

    // Move focus to tabs and verify OOB clamping on Right/Left.
    test.app_mut().tab = usize::MAX;
    let alpha_rect = test.widget_rect("Alpha").expect("Alpha tab");
    test.press_key(KEY_TAB, Modifiers::NONE);
    while test.focused_id() != test.find_by_label("Alpha").map(|w| w.id) {
        test.press_key(KEY_TAB, Modifiers::NONE);
    }
    test.press_key(KEY_RIGHT, Modifiers::NONE);
    assert_eq!(test.app().tab, 0);
    test.press_key(KEY_LEFT, Modifiers::NONE);
    assert_eq!(test.app().tab, 2);

    // Modal occlusion: hovering behind a modal must not paint hover state on segment or tab.
    test.app_mut().show_modal = true;
    test.move_to(470.0, 310.0);
    test.step();
    let baseline = test.surface().pixels().to_vec();

    let two_rect = test.widget_rect("Two").expect("Two segment");
    test.move_to(two_rect.x + two_rect.w * 0.5, two_rect.y + two_rect.h * 0.5);
    assert_ne!(test.pointer_shape(), PointerShape::Hand);
    assert_eq!(
        test.surface().pixels(),
        baseline.as_slice(),
        "occluded segmented_control must not paint hover fill behind modal"
    );

    test.move_to(
        alpha_rect.x + alpha_rect.w * 0.5,
        alpha_rect.y + alpha_rect.h * 0.5,
    );
    assert_ne!(test.pointer_shape(), PointerShape::Hand);
    assert_eq!(
        test.surface().pixels(),
        baseline.as_slice(),
        "occluded tabs must not paint hover fill behind modal"
    );
}

#[test]
fn number_field_large_floats_escape_restore_cmd_guard_and_nan_step() {
    struct NumEdgeApp {
        val: f64,
        min: f64,
        max: f64,
        rect: RectF,
    }
    impl App for NumEdgeApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 16.0), |ui| {
                self.rect = ui
                    .number_field("Amount", &mut self.val, self.min, self.max)
                    .rect;
            });
        }
    }

    let mut test = TestApp::new(
        NumEdgeApp {
            val: 1e20,
            min: -1e30,
            max: 1e30,
            rect: ZERO_RECT,
        },
        cfg(360.0, 160.0),
    )
    .expect("create NumEdgeApp");

    let r = test.app().rect;
    // Large float must not saturate via i64 formatting when focused and committed.
    test.click_at(r.x + 20.0, r.y + r.h * 0.5);
    test.press_key(KEY_ENTER, Modifiers::NONE);
    assert!(
        (test.app().val - 1e20).abs() / 1e20 < 1e-6,
        "large float must not saturate via i64, got {}",
        test.app().val
    );

    // Escape restores pre-edit value even after typing valid digits.
    test.app_mut().val = 10.0;
    test.app_mut().min = 0.0;
    test.app_mut().max = 100.0;
    test.step();
    test.press_shortcut("Ctrl+A").expect("Ctrl+A");
    test.type_text("42");
    test.press_key(KEY_ESC, Modifiers::NONE);
    assert!(
        (test.app().val - 10.0).abs() < 1e-6,
        "Escape must restore pre-edit value 10.0 after typing valid digits, got {}",
        test.app().val
    );

    // Command-modified key event carrying text must not insert into number_field.
    test.send_event(UiEvent::Key(KeyEvent {
        code: KEY_5,
        action: KeyAction::Pressed,
        modifiers: CTRL,
        symbol: Some('5'),
        text: String::from("5"),
    }));
    assert!(
        (test.app().val - 10.0).abs() < 1e-6,
        "Ctrl+5 must not insert digit into number_field, got {}",
        test.app().val
    );

    // Non-finite value recovers on stepper click.
    test.app_mut().val = f64::NAN;
    test.step();
    test.click_label("Amount increase").expect("click +");
    assert!(
        test.app().val.is_finite() && (0.0..=100.0).contains(&test.app().val),
        "apply_step must recover non-finite value, got {}",
        test.app().val
    );
}

#[test]
fn file_chooser_state_reset_and_long_filename_layout() {
    struct ChooserResetApp {
        open: bool,
        path: String,
        result: Option<FileChooserResult>,
    }
    impl App for ChooserResetApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            if self.open {
                let res = ui.file_chooser(FileChooserMode::OpenFile, &mut self.path);
                if res != FileChooserResult::Pending {
                    self.result = Some(res);
                    self.open = false;
                }
            }
        }
    }

    let dir_a = String::from("/tmp/ferrite_fc_reset_a");
    let dir_b = String::from("/tmp/ferrite_fc_reset_b");
    let _ = fs::create_dir(&dir_a);
    let _ = fs::create_dir(&dir_b);
    let long_name =
        "extremely_long_filename_for_overlap_check_0123456789_abcdefghijklmnopqrstuvwxyz_end.txt";
    let long_path = format!("{dir_a}/{long_name}");
    let hidden_a = format!("{dir_a}/.hidden_a");
    let file_b = format!("{dir_b}/second.txt");
    let _ = fs::write(&long_path, b"0123456789abcdef");
    let _ = fs::write(&hidden_a, b"h");
    let _ = fs::write(&file_b, b"b");

    let mut test = TestApp::new(
        ChooserResetApp {
            open: true,
            path: dir_a.clone(),
            result: None,
        },
        cfg(520.0, 420.0),
    )
    .expect("create ChooserResetApp");

    assert!(test.find_by_label(long_name).is_some());
    test.click_label("Hidden").expect("enable Hidden in dir_a");
    test.step();
    assert!(test.find_by_label(".hidden_a").is_some());
    test.assert_damage_matches_full().expect("damage matches");

    // Cancel and reopen pointed at dir_b: state must reset to dir_b (and Hidden=false).
    test.click_label("Cancel").expect("Cancel chooser");
    assert_eq!(test.app().result, Some(FileChooserResult::Cancelled));

    test.app_mut().path = dir_b.clone();
    test.app_mut().result = None;
    test.app_mut().open = true;
    test.step();
    assert!(
        test.find_by_label("second.txt").is_some(),
        "reopening file_chooser after Cancel must load new path_input directory"
    );
    assert!(
        test.find_by_label(long_name).is_none(),
        "stale directory entries must be cleared on close"
    );

    let _ = fs::remove_file(&long_path);
    let _ = fs::remove_file(&hidden_a);
    let _ = fs::remove_file(&file_b);
    let _ = fs::remove_dir(&dir_a);
    let _ = fs::remove_dir(&dir_b);
}

#[test]
fn text_field_drag_over_clear_numpad_nav_table_resize_and_progress_ids() {
    struct MinorApp {
        text: String,
        widths: [f32; 2],
        text_rect: RectF,
    }
    impl App for MinorApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.column_with(col(8.0, 12.0), |ui| {
                self.text_rect = ui
                    .text_field_with(
                        "Query",
                        &mut self.text,
                        &TextFieldOptions::default().clear_button(true),
                    )
                    .rect;
                let mut cols = [
                    TableColumn {
                        title: "ColA",
                        width: self.widths[0],
                        sortable: true,
                        resizable: true,
                    },
                    TableColumn {
                        title: "ColB",
                        width: self.widths[1],
                        sortable: false,
                        resizable: false,
                    },
                ];
                let (_, resized) = ui.table_header_resizable(
                    Id::new("minor_tbl"),
                    &mut cols,
                    None,
                    SortOrder::Ascending,
                );
                if resized {
                    self.widths = [cols[0].width, cols[1].width];
                }
                ui.row_with(row(8.0), |ui| {
                    ui.progress_bar(0.25);
                    ui.progress_bar(0.75);
                });
            });
        }
    }

    let mut test = TestApp::new(
        MinorApp {
            text: String::from("abcdef"),
            widths: [120.0, 100.0],
            text_rect: ZERO_RECT,
        },
        cfg(480.0, 260.0),
    )
    .expect("create MinorApp");

    // Two progress bars on the same row must have distinct widget IDs.
    let pbars: alloc::vec::Vec<Id> = test
        .widgets()
        .iter()
        .filter(|w| w.kind == "progress_bar")
        .map(|w| w.id)
        .collect();
    assert_eq!(pbars.len(), 2);
    assert_ne!(
        pbars[0], pbars[1],
        "horizontal progress bars on the same row must not collide IDs"
    );

    // Drag selection starting in text and crossing onto clear button continues selecting.
    let tr = test.app().text_rect;
    let cy = tr.y + tr.h * 0.5;
    test.mouse_down(tr.x + 8.0, cy, PointerButton::Primary);
    test.move_to(tr.right() - 10.0, cy);
    test.mouse_up(tr.right() - 10.0, cy, PointerButton::Primary);
    test.press_shortcut("Ctrl+C").expect("Ctrl+C");
    assert!(
        test.last_commands()
            .iter()
            .any(|c| matches!(c, WindowCommand::SetClipboard(t) if t.ends_with("ef"))),
        "drag selection must continue when pointer crosses clear button"
    );

    // Numpad KP4 with NumLock off acts as KEY_LEFT via navigation_code().
    test.press_key(KEY_END, Modifiers::NONE);
    test.press_key(KEY_KP4, Modifiers::NONE);
    test.type_text("X");
    assert_eq!(test.app().text, "abcdeXf");

    // Table header resize updates recorded column cell width on the same drag frame.
    let col_a = test.widget_rect("ColA").expect("ColA rect");
    let div_x = col_a.right();
    let div_y = col_a.y + col_a.h * 0.5;
    test.mouse_down(div_x, div_y, PointerButton::Primary);
    test.move_to(div_x + 30.0, div_y);
    let col_a_after = test.widget_rect("ColA").expect("ColA rect during drag");
    assert!(
        (col_a_after.w - test.app().widths[0]).abs() < 0.5,
        "recorded ColA cell width {} must match resized width {} on same frame",
        col_a_after.w,
        test.app().widths[0]
    );
    test.mouse_up(div_x + 30.0, div_y, PointerButton::Primary);
}
